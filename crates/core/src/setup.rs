//! Makes a project run on this computer: gets the tools it needs, and installs
//! its packages. All of this happens after the user has agreed to it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::fsutil::{create_private_dir, is_folder, look, remove_all, walk};
use crate::hash::{hash_file, hash_text};
use crate::journal::{Backup, InstallFolder, Journal, Step, WriteFile};
use crate::manifest::Manifest;
use crate::project::canonical;
use crate::python::{self, Environment, is_version, main_version};
use crate::runtime::{
    self, Install, Manager, Runtime, can_replace, find_program, installed_manager,
};
use crate::state::StateDir;
use crate::tools::{Tool, prepare};
use crate::{Error, Result};

/// Does the parts that a front end has to decide about.
pub trait Host {
    /// The next thing starts now.
    fn starts(&mut self, action: &Action<'_>);
    /// Runs a program, and returns whether it was successful.
    fn run(&mut self, command: &mut Command) -> io::Result<bool>;
    fn download(&mut self, url: &str) -> Result<Box<dyn Read>> {
        crate::download::open(url)
    }
}

pub enum Action<'a> {
    Get(&'a Tool),
    Install(&'a SetupStep),
}

/// Everything that is missing for the project to run here.
#[derive(Debug, Default, Serialize)]
pub struct SetupPlan {
    /// Tools to download. They are only used for projects from this tool.
    pub tools: Vec<Tool>,
    pub steps: Vec<SetupStep>,
    /// Programs that the user has to install.
    pub missing: Vec<String>,
    #[serde(skip)]
    record: Record,
}

/// Packages to install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupStep {
    /// The folder that is made, such as `web/node_modules`.
    pub creates: String,
    pub work: Work,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Work {
    Node(Install),
    Python {
        /// Such as `3.12`. Any version when it is not known.
        python: Option<String>,
        /// The one on the other computer.
        environment: Option<Environment>,
        /// Files of the project that list packages.
        files: Vec<Install>,
        /// The other computer has the same system, so that all of its packages
        /// also exist for this one.
        same_system: bool,
    },
}

/// Something that did not work. The rest was still done.
#[derive(Debug)]
pub struct Failure {
    /// The tool or folder.
    pub what: String,
    pub reason: Error,
}

/// What is remembered about a project on this computer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Record {
    version: u32,
    path: PathBuf,
    needs: Needs,
    /// Those of our own tools that the project uses.
    tools: Vec<Tool>,
    /// What was installed, to not do it again.
    done: BTreeMap<String, Done>,
}

const VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Done {
    /// Describes what was asked for.
    hash: String,
    /// Not every package manager makes a folder.
    made: bool,
}

/// What the project needs, whatever is on this computer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Needs {
    uses_node: bool,
    node: Option<String>,
    managers: Vec<Manager>,
    programs: Vec<String>,
    steps: Vec<SetupStep>,
}

impl Needs {
    fn from(manifest: &Manifest, has_modules: impl Fn(&Install) -> bool) -> Self {
        let runtimes = &manifest.runtimes;
        let there = |runtime| {
            let mut installed = runtimes.installed.iter();
            let found = installed.find(|i| i.runtime == runtime);
            found.map(|i| i.version.clone()).filter(|v| is_version(v))
        };
        let of = |runtime| {
            runtimes
                .installs
                .iter()
                .filter(move |i| i.runtime == runtime)
        };
        let mut steps: Vec<SetupStep> = of(Runtime::Node)
            .filter(|i| !has_modules(i))
            .map(|install| SetupStep {
                creates: below(&install.folder, "node_modules"),
                work: Work::Node(install.clone()),
            })
            .collect();
        steps.extend(python_steps(
            manifest,
            there(Runtime::Python),
            of(Runtime::Python),
        ));
        // Two lockfiles for one folder: the first one is as good as any other.
        let mut places = std::collections::BTreeSet::new();
        steps.retain(|s| places.insert(s.creates.clone()));
        Self {
            uses_node: of(Runtime::Node).next().is_some()
                || runtimes.required.iter().any(|r| r.runtime == Runtime::Node),
            node: there(Runtime::Node),
            managers: runtimes.managers.clone(),
            programs: runtimes.programs.clone(),
            steps,
        }
    }
}

/// One step for each environment on the other computer, and one for each file
/// with packages that has none.
fn python_steps<'a>(
    manifest: &'a Manifest,
    python: Option<String>,
    installs: impl Iterator<Item = &'a Install>,
) -> Vec<SetupStep> {
    let same_system = manifest.source.os == std::env::consts::OS;
    let mut files: Vec<Vec<Install>> = vec![Vec::new(); manifest.environments.len()];
    let mut others = Vec::new();
    for install in installs {
        // The closest one, in the same folder or above it.
        let covers = |e: &Environment| {
            let folder = e.folder();
            folder.is_empty()
                || install.folder == folder
                || install.folder.starts_with(&format!("{folder}/"))
        };
        let environments = manifest.environments.iter().enumerate();
        let closest = environments
            .filter(|(_, e)| covers(e))
            .max_by_key(|(n, e)| (e.folder().len(), std::cmp::Reverse(*n)));
        match closest {
            Some((n, _)) => files[n].push(install.clone()),
            None => others.push(install),
        }
    }
    let mut out = Vec::new();
    for (environment, files) in manifest.environments.iter().zip(files) {
        out.push(SetupStep {
            creates: environment.path.clone(),
            work: Work::Python {
                python: Some(environment.main_version().to_owned()),
                environment: Some(environment.clone()),
                files,
                same_system,
            },
        });
    }
    for install in others {
        out.push(SetupStep {
            creates: below(&install.folder, ".venv"),
            work: Work::Python {
                python: python.as_deref().map(|v| main_version(v).to_owned()),
                environment: None,
                files: vec![install.clone()],
                same_system,
            },
        });
    }
    out
}

fn below(folder: &str, name: &str) -> String {
    match folder {
        "" => name.to_owned(),
        folder => format!("{folder}/{name}"),
    }
}

impl SetupPlan {
    pub(crate) fn new(
        state: &StateDir,
        target: &Path,
        manifest: &Manifest,
        has_modules: impl Fn(&Install) -> bool,
    ) -> Self {
        let mut record = read_record(state, target).unwrap_or_default();
        record.needs = Needs::from(manifest, has_modules);
        Self::from(record, state, target)
    }

    fn from(mut record: Record, state: &StateDir, target: &Path) -> Self {
        record.version = VERSION;
        target.clone_into(&mut record.path);
        let mut missing = runtime::missing_programs(&record.needs.programs);
        let steps: Vec<SetupStep> = record.needs.steps.clone();
        let mut steps: Vec<SetupStep> = steps
            .into_iter()
            .filter(|s| !record.is_done(s, target))
            .collect();
        record.tools = choose_tools(&record.needs, &mut missing);
        if missing.iter().any(|m| m == NODE) {
            steps.retain(|s| !matches!(s.work, Work::Node(_)));
        }
        let tools = record.tools.iter();
        let tools = tools.filter(|t| !t.is_installed(state.tools()));
        // Not needed any more when everything is installed.
        let is_wanted = |t: &&Tool| **t != Tool::Uv || steps.iter().any(SetupStep::is_python);
        Self {
            tools: tools.filter(is_wanted).cloned().collect(),
            steps,
            missing,
            record,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty() && self.steps.is_empty()
    }

    /// The project needs `carryon run` to find its tools or packages.
    pub fn needs_run(&self) -> bool {
        self.record.tools.iter().any(|t| *t != Tool::Uv)
            || self.record.needs.steps.iter().any(SetupStep::is_python)
    }

    /// The project uses Node.js, and not only Python.
    pub fn uses_node(&self) -> bool {
        self.record.needs.uses_node
    }

    /// Does all of it. The project stays usable when something fails, so this
    /// returns what failed instead of stopping there.
    pub fn run(&self, state: &StateDir, host: &mut dyn Host) -> Result<Vec<Failure>> {
        let locked = state.lock()?;
        let target = &self.record.path;
        // The backups of the last unpack also cover this.
        let mut journals = locked.journals()?;
        let journal = journals
            .pop()
            .filter(|(_, j)| j.finished && j.target == *target);
        if let Some((dir, _)) = &journal {
            keep_record(&state.record(target), dir)?;
        }
        let mut work = Setup {
            tools: state.tools().to_path_buf(),
            place: state.record(target),
            record: self.record.clone(),
            journal,
            failures: Vec::new(),
        };
        work.save()?;
        work.run(self, host)?;
        Ok(work.failures)
    }
}

impl SetupStep {
    fn is_python(&self) -> bool {
        matches!(self.work, Work::Python { .. })
    }
}

const NODE: &str = "Node.js";

/// The tools that this computer does not have in a version that fits.
fn choose_tools(needs: &Needs, missing: &mut Vec<String>) -> Vec<Tool> {
    let mut out = Vec::new();
    if needs.uses_node {
        let here = runtime::installed(Runtime::Node).map(|i| i.version);
        match (&needs.node, here) {
            (Some(there), Some(here)) if can_replace(&here, there) => {}
            (Some(there), _) => out.push(Tool::Node {
                version: there.clone(),
            }),
            (None, Some(_)) => {}
            (None, None) => missing.push(NODE.to_owned()),
        }
    }
    let python = needs.steps.iter().any(SetupStep::is_python);
    let mut uv = python;
    for manager in &needs.managers {
        let here = installed_manager(&manager.name);
        let fits = match (&manager.version, here) {
            (Some(there), Some(here)) => can_replace(&here, there),
            (None, here) => here.is_some(),
            (Some(_), None) => false,
        };
        if fits {
            continue;
        }
        if manager.name == "uv" {
            uv = true;
            continue;
        }
        let tool = Tool::Manager {
            name: manager.name.clone(),
            version: manager.version.clone(),
        };
        uv = uv || tool.needs_uv();
        // The others come with npm.
        if tool.needs_uv() || !missing.iter().any(|m| m == NODE) {
            out.push(tool);
        }
    }
    if uv {
        let after_node = usize::from(matches!(out.first(), Some(Tool::Node { .. })));
        out.insert(after_node, Tool::Uv);
    }
    out
}

impl Record {
    fn is_done(&self, step: &SetupStep, target: &Path) -> bool {
        let is_here = target.is_dir() && matches!(is_folder(target, &step.creates), Ok(true));
        if let Work::Python {
            environment: Some(there),
            same_system: true,
            ..
        } = &step.work
            && is_here
            && python::read(target, &step.creates).is_some_and(|here| here.is_like(there))
        {
            return true;
        }
        self.done
            .get(&step.creates)
            .is_some_and(|d| d.hash == step.hash(target) && (is_here || !d.made))
    }
}

impl SetupStep {
    /// Changes when something else has to be installed.
    fn hash(&self, target: &Path) -> String {
        let files = match &self.work {
            Work::Node(install) => std::slice::from_ref(install),
            Work::Python { files, .. } => files,
        };
        let mut text = serde_json::to_string(self).unwrap_or_default();
        for file in files {
            text.push('\n');
            if target.is_dir() && matches!(look(target, &file.source), Ok(Some(_))) {
                text.push_str(&hash_file(&target.join(&file.source)).unwrap_or_default());
            }
        }
        hash_text(&text)
    }
}

fn read_record(state: &StateDir, target: &Path) -> Option<Record> {
    let json = fs::read(state.record(target)).ok()?;
    let record: Record = serde_json::from_slice(&json).ok()?;
    (record.version == VERSION && record.path == target).then_some(record)
}

const OLD_RECORD: &str = "record.json";

/// Keeps what was known before the unpack. An empty file means nothing.
fn keep_record(record: &Path, dir: &Path) -> Result<()> {
    let copy = dir.join(OLD_RECORD);
    if copy.exists() {
        return Ok(());
    }
    let old = fs::read(record).unwrap_or_default();
    write_private(&copy, &old)
}

/// Goes back to what was known before the unpack.
pub(crate) fn forget(record: &Path, dir: &Path) -> Result<()> {
    match fs::read(dir.join(OLD_RECORD)) {
        Ok(old) if !old.is_empty() => write_private(record, &old),
        Ok(_) => remove_all(record),
        Err(_) => Ok(()),
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let folder = path.parent().unwrap_or(path);
    create_private_dir(folder)?;
    let write = || -> io::Result<()> {
        let mut file = NamedTempFile::new_in(folder)?;
        file.write_all(data)?;
        file.persist(path)?;
        Ok(())
    };
    write().map_err(Error::io("write", path))
}

struct Setup {
    tools: PathBuf,
    /// The file of the record.
    place: PathBuf,
    record: Record,
    journal: Option<(PathBuf, Journal)>,
    failures: Vec<Failure>,
}

impl Setup {
    fn save(&self) -> Result<()> {
        let json = serde_json::to_vec(&self.record)
            .map_err(|e| Error::io("write", &self.place)(e.into()))?;
        write_private(&self.place, &json)
    }

    fn run(&mut self, plan: &SetupPlan, host: &mut dyn Host) -> Result<()> {
        for tool in &plan.tools {
            host.starts(&Action::Get(tool));
            let path = search_path(&self.tools, &self.record.tools, None);
            if let Err(reason) = tool.install(&self.tools, &path, host) {
                self.failures.push(Failure {
                    what: tool.name().to_owned(),
                    reason,
                });
            }
        }
        // The files can be newer than when the plan was made.
        let target = self.record.path.clone();
        let steps = plan.steps.iter();
        let steps: Vec<&SetupStep> = steps.filter(|s| !self.record.is_done(s, &target)).collect();
        if steps.is_empty() {
            return Ok(());
        }
        let before = match &self.journal {
            Some((dir, journal)) => journal.differences(dir)?,
            None => Vec::new(),
        };
        let settings = self.back_up_settings()?;
        for step in steps {
            host.starts(&Action::Install(step));
            let result = match &step.work {
                Work::Node(install) => self.install_node(step, install, host),
                Work::Python { .. } => self.install_python(step, host),
            };
            match result {
                Ok(()) => {
                    let made = is_folder(&target, &step.creates)?;
                    let hash = step.hash(&target);
                    let done = Done { hash, made };
                    self.record.done.insert(step.creates.clone(), done);
                    self.save()?;
                }
                Err(reason) => self.failures.push(Failure {
                    what: step.creates.clone(),
                    reason,
                }),
            }
        }
        self.add_settings(settings)?;
        if let Some((dir, journal)) = &mut self.journal {
            journal.accept(&before, dir)?;
            journal.save(dir)?;
        }
        Ok(())
    }

    /// Some packages change the settings of Git when they are installed.
    fn back_up_settings(&self) -> Result<Option<Backup>> {
        let Some((dir, journal)) = &self.journal else {
            return Ok(None);
        };
        let is_new = |s: &Step| matches!(s, Step::CreateProject { .. });
        let root = &self.record.path;
        if journal.steps.iter().any(is_new) || !matches!(look(root, SETTINGS), Ok(Some(_))) {
            return Ok(None);
        }
        let path = root.join(SETTINGS);
        let hash = hash_file(&path).map_err(Error::io("read", path))?;
        // Far away from the numbers of the unpack.
        let number = 1_000_000 + journal.steps.len();
        Backup::create(root, SETTINGS, &hash, dir, number).map(Some)
    }

    fn add_settings(&mut self, before: Option<Backup>) -> Result<()> {
        let (Some(before), Some((_, journal))) = (before, &mut self.journal) else {
            return Ok(());
        };
        let path = self.record.path.join(SETTINGS);
        let after = hash_file(&path).map_err(Error::io("read", path))?;
        if after != before.sha256 {
            journal.steps.push(Step::WriteFile(WriteFile {
                base: self.record.path.clone(),
                place: SETTINGS.to_owned(),
                source: PathBuf::new(),
                before: Some(before),
                after,
                private: false,
                executable: false,
                modified: None,
            }));
        }
        Ok(())
    }

    /// Moves what is there out of the way, and writes down that this folder is
    /// going to be made.
    fn make_room(&mut self, place: &str) -> Result<()> {
        let path = self.record.path.join(place);
        let is_here = is_folder(&self.record.path, place)?;
        let Some((dir, journal)) = &mut self.journal else {
            // Nothing can be kept, so nothing is replaced.
            return if is_here {
                Err(Error::InTheWay(path))
            } else {
                Ok(())
            };
        };
        let known = journal.steps.iter().find_map(|s| match s {
            Step::InstallFolder(install) if install.path == path => Some(s.clone()),
            _ => None,
        });
        let step = match known {
            Some(step) => step,
            None => {
                let work = self.record.path.join(".git/carryon").join(&journal.id);
                let old = work.join(format!("was-{}", journal.steps.len()));
                let step = Step::InstallFolder(InstallFolder {
                    path,
                    old: is_here.then_some(old),
                });
                journal.steps.push(step.clone());
                journal.save(dir)?;
                step
            }
        };
        step.run(dir, &journal.id)
    }

    /// A program with the right tools around it, run in a folder of the
    /// project.
    fn command(&self, program: &str, folder: &str, environment: Option<&Path>) -> Result<Command> {
        let root = &self.record.path;
        let folder = match folder {
            "" => root.clone(),
            folder if is_folder(root, folder)? => root.join(folder),
            folder => return Err(Error::NotADirectory(root.join(folder))),
        };
        let path = search_path(&self.tools, &self.record.tools, environment);
        let file = find_program(program, &path)
            .ok_or_else(|| Error::ProgramMissing(program.to_owned()))?;
        let mut command = Command::new(file);
        // Nobody could answer a question.
        command.current_dir(folder).stdin(Stdio::null());
        prepare(&mut command, &self.tools, &path);
        if let Some(environment) = environment {
            command
                .env("VIRTUAL_ENV", environment)
                .env("UV_PROJECT_ENVIRONMENT", environment);
        }
        Ok(command)
    }

    fn install_node(
        &mut self,
        step: &SetupStep,
        install: &Install,
        host: &mut dyn Host,
    ) -> Result<()> {
        let [program, arguments @ ..] = install.command.as_slice() else {
            return Err(Error::ProgramMissing(install.manager.clone()));
        };
        let mut command = self.command(program, &install.folder, None)?;
        // Workspaces have more of these folders.
        let mut before = self.modules(&install.folder)?;
        if !before.contains(&step.creates) {
            before.push(step.creates.clone());
        }
        for place in &before {
            self.make_room(place)?;
        }
        let worked = run(host, command.args(arguments), program);
        for place in self.modules(&install.folder)? {
            if let Some((dir, journal)) = &mut self.journal
                && !before.contains(&place)
            {
                journal.steps.push(Step::InstallFolder(InstallFolder {
                    path: self.record.path.join(place),
                    old: None,
                }));
                journal.save(dir)?;
            }
        }
        worked
    }

    /// The folders with packages for Node.js that belong to a folder.
    fn modules(&self, folder: &str) -> Result<Vec<String>> {
        let root = &self.record.path;
        let others: Vec<&str> = self
            .record
            .needs
            .steps
            .iter()
            .filter_map(|s| match &s.work {
                Work::Node(i) if i.folder != folder => Some(i.folder.as_str()),
                _ => None,
            })
            .collect();
        let mut out = Vec::new();
        walk(&root.join(folder), |path, name| {
            let place = below(folder, name);
            let last = name.rsplit('/').next().unwrap_or(name);
            if last == "node_modules" {
                out.push(place);
                return false;
            }
            last != ".git" && !path.join("pyvenv.cfg").exists() && !others.contains(&&*place)
        })?;
        Ok(out)
    }

    fn install_python(&mut self, step: &SetupStep, host: &mut dyn Host) -> Result<()> {
        let Work::Python {
            python,
            environment,
            files,
            same_system,
        } = &step.work
        else {
            return Ok(());
        };
        let root = self.record.path.clone();
        let path = root.join(&step.creates);
        if is_folder(&root, &step.creates)? && !path.join("pyvenv.cfg").exists() {
            return Err(Error::NotAnEnvironment(step.creates.clone()));
        }
        let mut python = Python {
            setup: self,
            step,
            path,
            python: python.as_deref(),
            host,
        };
        let there = environment.as_ref();
        // The very same packages are the best. Some only exist for the other
        // system, and then the files of the project know which ones fit.
        if let Some(there) = there
            && !there.packages.is_empty()
            && (*same_system || files.is_empty())
        {
            python.make(false)?;
            match python.install_same(there) {
                Ok(()) if there.others.is_empty() || files.is_empty() => return Ok(()),
                Ok(()) => return python.install_files(files, None),
                Err(reason) if files.is_empty() => return Err(reason),
                Err(_) => {}
            }
        }
        python.make(true)?;
        python.install_files(files, there)?;
        for folder in there.iter().flat_map(|t| &t.own) {
            python.install_own(folder, false)?;
        }
        Ok(())
    }
}

fn run(host: &mut dyn Host, command: &mut Command, name: &str) -> Result<()> {
    if host.run(command).map_err(Error::io("run", name))? {
        Ok(())
    } else {
        Err(Error::ProgramFailed(name.to_owned()))
    }
}

/// Fills one environment.
struct Python<'a> {
    setup: &'a mut Setup,
    step: &'a SetupStep,
    path: PathBuf,
    python: Option<&'a str>,
    host: &'a mut dyn Host,
}

impl Python<'_> {
    fn uv(&mut self, folder: &str, arguments: &[&str]) -> Result<()> {
        let uv = Tool::Uv.programs(&self.setup.tools);
        let program = find_program("uv", uv.as_os_str())
            .ok_or_else(|| Error::ProgramMissing("uv".to_owned()))?;
        let mut command = self.setup.command("uv", folder, Some(&self.path))?;
        // The tested version, even when there is another one.
        let mut own = Command::new(program);
        own.args(arguments).stdin(Stdio::null());
        if let Some(folder) = command.get_current_dir() {
            own.current_dir(folder);
        }
        for (name, value) in command.get_envs() {
            match value {
                Some(value) => own.env(name, value),
                None => own.env_remove(name),
            };
        }
        command = own;
        run(self.host, &mut command, "uv")
    }

    /// Makes an empty one, with `pip` if nothing else would bring it.
    fn make(&mut self, pip: bool) -> Result<()> {
        self.setup.make_room(&self.step.creates)?;
        let path = self.path.to_string_lossy().into_owned();
        let mut arguments = vec!["venv", "--no-project"];
        if let Some(python) = self.python {
            arguments.extend(["--python", python]);
        }
        if pip {
            arguments.push("--seed");
        }
        arguments.push(&path);
        self.uv("", &arguments)
    }

    fn folder(&self) -> &str {
        self.step.creates.rsplit_once('/').map_or("", |(f, _)| f)
    }

    /// A file with the exact versions of all packages.
    fn list(&self, there: &Environment) -> Result<NamedTempFile> {
        let folder = &self.setup.tools;
        let write = || -> io::Result<NamedTempFile> {
            let mut file = NamedTempFile::with_suffix_in(".txt", folder)?;
            for package in &there.packages {
                writeln!(file, "{}=={}", package.name, package.version)?;
            }
            file.flush()?;
            Ok(file)
        };
        write().map_err(Error::io("create a file in", folder))
    }

    fn install_same(&mut self, there: &Environment) -> Result<()> {
        let list = self.list(there)?;
        let list = list.path().to_string_lossy();
        let folder = self.folder().to_owned();
        self.uv(&folder, &["pip", "install", "--no-deps", "-r", &list])?;
        for own in &there.own {
            self.install_own(own, true)?;
        }
        Ok(())
    }

    /// Installs a folder of the project itself, in place.
    fn install_own(&mut self, folder: &str, alone: bool) -> Result<()> {
        let mut arguments = vec!["pip", "install"];
        if alone {
            arguments.push("--no-deps");
        }
        arguments.extend(["-e", "."]);
        self.uv(folder, &arguments)
    }

    fn install_files(&mut self, files: &[Install], there: Option<&Environment>) -> Result<()> {
        for file in files {
            let name = file.source.rsplit('/').next().unwrap_or(&file.source);
            match file.manager.as_str() {
                "pip" => {
                    let plain = ["pip", "install", "-r", name];
                    // As close to the other computer as this system allows.
                    if let Some(there) = there.filter(|t| !t.packages.is_empty()) {
                        let list = self.list(there)?;
                        let list = list.path().to_string_lossy();
                        let close = [&plain[..], &["-c", &list]].concat();
                        if self.uv(&file.folder, &close).is_ok() {
                            continue;
                        }
                    }
                    self.uv(&file.folder, &plain)?;
                }
                "uv" => self.uv(&file.folder, &["sync", "--frozen", "--inexact"])?,
                program => {
                    let command = self.setup.command(program, &file.folder, Some(&self.path));
                    let mut command = command?;
                    command
                        .args(&file.command[1..])
                        .env("POETRY_VIRTUALENVS_IN_PROJECT", "true")
                        .env("PIPENV_VENV_IN_PROJECT", "1");
                    run(self.host, &mut command, program)?;
                }
            }
        }
        Ok(())
    }
}

const SETTINGS: &str = ".git/config";

/// Our tools first, except the one that is only needed for installing.
fn search_path(tools: &Path, used: &[Tool], environment: Option<&Path>) -> OsString {
    let programs = if cfg!(windows) { "Scripts" } else { "bin" };
    let mut out: Vec<PathBuf> = environment.iter().map(|e| e.join(programs)).collect();
    let own = used.iter().filter(|t| **t != Tool::Uv);
    out.extend(own.map(|t| t.programs(tools)));
    let usual = std::env::var_os("PATH").unwrap_or_default();
    out.extend(std::env::split_paths(&usual));
    if used.contains(&Tool::Uv) {
        out.push(Tool::Uv.programs(tools));
    }
    std::env::join_paths(out).unwrap_or(usual)
}

/// What is still missing for the project in `folder`, for example because the
/// computer was offline.
pub fn unfinished(state: &StateDir, folder: &Path) -> Result<SetupPlan> {
    let record = find_record(state, folder)?.ok_or(Error::NoSetup)?;
    let target = record.path.clone();
    Ok(SetupPlan::from(record, state, &target))
}

fn find_record(state: &StateDir, folder: &Path) -> Result<Option<Record>> {
    let folder = canonical(folder)?;
    let found = folder.ancestors().find_map(|f| read_record(state, f));
    Ok(found)
}

/// Prepares a program so that it finds the tools and packages of the project
/// that `folder` is in. Elsewhere, it is run as usual.
pub fn command(state: &StateDir, folder: &Path, program: &str) -> Result<Command> {
    let record = find_record(state, folder)?.unwrap_or_default();
    let folder = canonical(folder)?;
    let environments = record.needs.steps.iter().filter(|s| s.is_python());
    let environments: Vec<PathBuf> = environments.map(|s| record.path.join(&s.creates)).collect();
    // The closest one, or the only one.
    let mut above = folder.ancestors();
    let closest = above.find_map(|f| environments.iter().find(|e| e.parent() == Some(f)));
    let environment = closest.or(match environments.as_slice() {
        [only] => Some(only),
        _ => None,
    });
    let environment = environment.filter(|e| e.is_dir()).map(PathBuf::as_path);
    let path = search_path(state.tools(), &record.tools, environment);
    let file = if program.contains(['/', '\\']) {
        PathBuf::from(program)
    } else {
        find_program(program, &path).ok_or_else(|| Error::ProgramMissing(program.to_owned()))?
    };
    let mut command = Command::new(file);
    command.env("PATH", path);
    if record.tools.contains(&Tool::Uv) {
        command.env("UV_PYTHON_INSTALL_DIR", state.tools().join("python"));
    }
    if let Some(environment) = environment {
        command
            .env("VIRTUAL_ENV", environment)
            .env_remove("PYTHONHOME");
    }
    Ok(command)
}
