//! Changes paths and ids inside chat files. Only the exact text of known fields
//! is replaced. Every other byte of the file stays as it was, including number
//! formats, unknown fields, and damaged lines.

use std::borrow::Cow;
use std::fmt;
use std::io::{self, BufRead, Write};

use serde::Deserialize;
use serde::de::{MapAccess, Visitor};
use serde_json::value::RawValue;

use crate::jsonl::{read_lines, split_ending};
use crate::paths::{PathStyle, relative_to};

/// One step from the outside of a JSON value to a field.
#[derive(Debug, Clone, Copy)]
pub enum Step {
    Key(&'static str),
    /// Every element of an array, or every value of an object.
    Each,
}

/// The fields of one chat format that hold paths or the id of the chat.
#[derive(Debug, Clone, Copy)]
pub struct Fields {
    pub paths: &'static [&'static [Step]],
    pub ids: &'static [&'static [Step]],
}

/// Moves paths from one project folder to another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathMap {
    pub from: String,
    pub from_style: PathStyle,
    pub to: String,
    pub to_style: PathStyle,
}

impl PathMap {
    /// `None` when the path is outside the project.
    pub fn apply(&self, path: &str) -> Option<String> {
        let relative = relative_to(&self.from, path, self.from_style)?;
        Some(self.to_style.join(&self.to, &relative))
    }
}

pub(crate) struct Rewriter<'a> {
    pub fields: Fields,
    pub paths: &'a PathMap,
    /// Old and new id, when a chat is stored as a copy.
    pub id: Option<(&'a str, &'a str)>,
}

#[derive(Clone, Copy)]
enum Kind {
    Path,
    Id,
}

type Target = (&'static [Step], Kind);
type Edit = (usize, usize, String);

impl Rewriter<'_> {
    pub fn copy(&self, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
        let targets: Vec<Target> = self
            .fields
            .paths
            .iter()
            .map(|p| (*p, Kind::Path))
            .chain(self.fields.ids.iter().map(|p| (*p, Kind::Id)))
            .collect();
        read_lines(input, |line, whole| {
            let (text, _) = split_ending(line);
            let text = whole.then(|| std::str::from_utf8(text).ok()).flatten();
            let mut edits = Vec::new();
            if let Some(text) = text
                && self.find(text, text, &targets, &mut edits).is_err()
            {
                // Not valid JSON: keep the line exactly as it is.
                edits.clear();
            }
            edits.sort_unstable_by_key(|e| e.0);
            let mut done = 0;
            for (start, end, new) in edits {
                output.write_all(&line[done..start])?;
                output.write_all(new.as_bytes())?;
                done = end;
            }
            output.write_all(&line[done..])
        })
    }

    /// Finds the fields inside `value`, which is a part of `line`.
    fn find(
        &self,
        line: &str,
        value: &str,
        targets: &[Target],
        edits: &mut Vec<Edit>,
    ) -> serde_json::Result<()> {
        let inside = |step: fn(&Step, &str) -> bool, key: &str| -> Vec<Target> {
            let matching = targets.iter().filter_map(|(path, kind)| {
                let (first, rest) = path.split_first()?;
                step(first, key).then_some((rest, *kind))
            });
            matching.collect()
        };
        for (_, kind) in targets.iter().filter(|(path, _)| path.is_empty()) {
            if value.starts_with('"')
                && let Ok(old) = serde_json::from_str::<String>(value)
                && let Some(new) = self.replace(&old, *kind)
                && new != old
            {
                let start = value.as_ptr().addr() - line.as_ptr().addr();
                edits.push((start, start + value.len(), serde_json::to_string(&new)?));
            }
        }
        if value.starts_with('{') {
            for (key, field) in serde_json::from_str::<Object>(value)?.0 {
                let step = |s: &Step, key: &str| match s {
                    Step::Key(k) => *k == key,
                    Step::Each => true,
                };
                let targets = inside(step, &key);
                if !targets.is_empty() {
                    self.find(line, field.get(), &targets, edits)?;
                }
            }
        } else if value.starts_with('[') {
            let targets = inside(|s, _| matches!(s, Step::Each), "");
            if !targets.is_empty() {
                for item in serde_json::from_str::<Vec<&RawValue>>(value)? {
                    self.find(line, item.get(), &targets, edits)?;
                }
            }
        }
        Ok(())
    }

    fn replace(&self, old: &str, kind: Kind) -> Option<String> {
        match kind {
            Kind::Path => self.paths.apply(old),
            Kind::Id => {
                let (from, to) = self.id?;
                (old == from).then(|| to.to_owned())
            }
        }
    }
}

/// The fields of an object in order, with their exact text. Repeated names are
/// kept, unlike in a map.
struct Object<'a>(Vec<(Cow<'a, str>, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Object<'a> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Object<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Object<'de>, A::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry::<String, &'de RawValue>()? {
                    fields.push((Cow::Owned(entry.0), entry.1));
                }
                Ok(Object(fields))
            }
        }
        deserializer.deserialize_map(Fields)
    }
}

#[cfg(test)]
mod tests {
    use super::Step::{Each, Key};
    use super::*;

    const FIELDS: Fields = Fields {
        paths: &[
            &[Key("cwd")],
            &[Key("deep"), Key("roots"), Each],
            &[Key("map"), Each, Key("cwd")],
        ],
        ids: &[&[Key("sessionId")]],
    };

    fn unix() -> PathMap {
        PathMap {
            from: "/work/app".into(),
            from_style: PathStyle::Unix,
            to: "/home/bo/my app".into(),
            to_style: PathStyle::Unix,
        }
    }

    fn run(paths: &PathMap, id: Option<(&str, &str)>, input: &[u8]) -> Vec<u8> {
        let rewriter = Rewriter {
            fields: FIELDS,
            paths,
            id,
        };
        let mut out = Vec::new();
        rewriter.copy(input, &mut out).unwrap();
        out
    }

    fn text(paths: &PathMap, input: &str) -> String {
        String::from_utf8(run(paths, None, input.as_bytes())).unwrap()
    }

    #[test]
    fn changes_only_known_fields() {
        let input = concat!(
            r#"{ "cwd" : "/work/app/src",  "n":1.10, "e":1E5, "u":"\u00e9", "x":"\ud83d","#,
            r#""message":{"cwd":"/work/app","text":"see /work/app/src"},"#,
            r#""deep":{"roots":["/work/app","/work/app2","/other",7]},"#,
            r#""map":{"a":{"cwd":"/work/app"},"b":null}, "cwd":"/work/app" }"#,
            "\r\n",
            r#"{"cwd":"/work/app2"}"#,
            "\n",
            r#"{"cwd":"/work"}"#,
        );
        let expected = concat!(
            r#"{ "cwd" : "/home/bo/my app/src",  "n":1.10, "e":1E5, "u":"\u00e9", "x":"\ud83d","#,
            r#""message":{"cwd":"/work/app","text":"see /work/app/src"},"#,
            r#""deep":{"roots":["/home/bo/my app","/work/app2","/other",7]},"#,
            r#""map":{"a":{"cwd":"/home/bo/my app"},"b":null}, "cwd":"/home/bo/my app" }"#,
            "\r\n",
            r#"{"cwd":"/work/app2"}"#,
            "\n",
            r#"{"cwd":"/work"}"#,
        );
        assert_eq!(text(&unix(), input), expected);
    }

    #[test]
    fn keeps_damaged_lines() {
        let input = b"{\"cwd\":\"/work/app\"\n\n[]\n\"/work/app\"\n{\"cwd\":\"/work/app\"} x\n\xff{\"cwd\":\"/work/app\"}\nnull";
        assert_eq!(run(&unix(), None, input), input);
    }

    #[test]
    fn converts_between_systems_and_back() {
        let map = PathMap {
            from: r"C:\Users\Ann\app".into(),
            from_style: PathStyle::Windows,
            to: "/home/ann/app".into(),
            to_style: PathStyle::Unix,
        };
        let back = PathMap {
            from: map.to.clone(),
            from_style: map.to_style,
            to: map.from.clone(),
            to_style: map.from_style,
        };
        let windows = "{\"cwd\":\"C:\\\\Users\\\\Ann\\\\app\\\\src\\\\ü x\"}\n";
        let unix = "{\"cwd\":\"/home/ann/app/src/ü x\"}\n";
        assert_eq!(text(&map, windows), unix);
        assert_eq!(text(&back, unix), windows);
        assert_eq!(
            text(&map, "{\"cwd\":\"c:/users/ann/APP\"}"),
            "{\"cwd\":\"/home/ann/app\"}"
        );
        let neighbour = "{\"cwd\":\"C:\\\\Users\\\\Ann\\\\app2\"}";
        assert_eq!(text(&map, neighbour), neighbour);
    }

    #[test]
    fn changes_ids_only_when_they_match() {
        let input = b"{\"sessionId\":\"a\",\"id\":\"a\"}\n{\"sessionId\":\"b\"}\n";
        let expected = b"{\"sessionId\":\"new\",\"id\":\"a\"}\n{\"sessionId\":\"b\"}\n";
        assert_eq!(run(&unix(), Some(("a", "new")), input), expected);
        assert_eq!(run(&unix(), None, input), input);
    }
}
