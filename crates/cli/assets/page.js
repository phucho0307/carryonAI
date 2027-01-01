"use strict";
// Talks only to carryon on this computer.
const $ = (id) => document.getElementById(id);
let key = null;
let seen = -1;
let ended = false;

const show = (id, on) => { $(id).hidden = !on; };
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));

async function call(path, body, type = "text/plain") {
  const answer = await fetch(path, {
    method: "POST", body, headers: { "X-Carryon": key ?? "", "Content-Type": type },
  });
  if (!answer.ok) throw new Error(String(answer.status));
  return answer;
}

function stop(title, text) {
  ended = true;
  for (const id of ["show", "type", "ask", "progress", "problem", "details"]) show(id, false);
  $("title").textContent = title;
  $("text").textContent = text;
}

function problem(text) {
  $("problem").textContent = text ?? "";
  show("problem", Boolean(text));
}

function render(state) {
  $("title").textContent = state.title;
  $("text").textContent = state.text;
  problem(state.problem);
  show("show", state.view === "show");
  show("type", state.view === "type");
  show("ask", state.view === "ask");
  show("progress", state.view === "busy");
  show("details", Boolean(state.details));
  $("details").textContent = state.details ?? "";
  if (state.view === "show") {
    $("digits").textContent = state.digits;
    $("command").textContent = state.command;
  }
  if (state.view === "type") {
    $("number").focus();
    $("number").select();
  }
  if (state.view === "ask") {
    $("yes").textContent = state.yes;
    $("no").textContent = state.no;
    $("yes").disabled = $("no").disabled = false;
  }
  if (state.view === "busy") {
    if (state.percent === null) $("progress").removeAttribute("value");
    else $("progress").value = state.percent;
  }
  ended = state.view === "end";
}

async function answer(yes) {
  $("yes").disabled = $("no").disabled = true;
  try { await call(`/answer/${seen}`, yes ? "yes" : "no"); } catch { /* See above. */ }
}

$("yes").addEventListener("click", () => answer(true));
$("no").addEventListener("click", () => answer(false));
$("form").addEventListener("submit", async (event) => {
  event.preventDefault();
  try { await call("/number", $("number").value); } catch { /* See above. */ }
});

async function main() {
  key = sessionStorage.getItem("key");
  const link = location.pathname.slice(1);
  if (link) {
    // The link works once, so take it out of the address and the history.
    history.replaceState(null, "", "/");
    try {
      key = await (await call("/open", link)).text();
      sessionStorage.setItem("key", key);
    } catch {
      stop("This link was already used", "Go back to the terminal, press Ctrl-C, and start again.");
      return;
    }
  }
  while (!ended) {
    try {
      const state = await (await call("/state", String(seen))).json();
      if (state) { seen = state.number; render(state); }
    } catch (error) {
      if (error.message === "403") stop("This page is not in use", "Go back to the terminal and start again.");
      else stop("carryon has stopped", "The terminal says why.");
      return;
    }
    await sleep(300);
  }
}
main();
