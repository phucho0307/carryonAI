"use strict";
// Talks only to carryon on this computer.
const $ = (id) => document.getElementById(id);
const FRAME_WIDTH = 1280;
let key = null;
let seen = -1;
let ended = false;
let camera = null;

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
  stopCamera();
  for (const id of ["show", "scan", "ask", "progress", "problem", "details"]) show(id, false);
  $("title").textContent = title;
  $("text").textContent = text;
}

function draw(rows) {
  const quiet = 4, size = rows.length + quiet * 2, scale = 12;
  const canvas = $("qr"), pen = canvas.getContext("2d");
  canvas.width = canvas.height = size * scale;
  pen.fillStyle = "#fff";
  pen.fillRect(0, 0, canvas.width, canvas.height);
  pen.fillStyle = "#000";
  rows.forEach((row, y) => [...row].forEach((c, x) => {
    if (c === "1") pen.fillRect((x + quiet) * scale, (y + quiet) * scale, scale, scale);
  }));
}

function problem(text) {
  $("problem").textContent = text ?? "";
  show("problem", Boolean(text));
}

async function startCamera() {
  if (camera) return;
  camera = "starting";
  try {
    const stream = await navigator.mediaDevices.getUserMedia({
      audio: false, video: { width: { ideal: 1280 }, height: { ideal: 720 } },
    });
    if (camera !== "starting") { stream.getTracks().forEach((t) => t.stop()); return; }
    camera = stream;
    $("camera").srcObject = stream;
    await $("camera").play();
    look(stream);
  } catch {
    camera = "none";
    show("camera", false);
    problem("The camera cannot be used here. Allow it in the browser and reload this page, or type the code.");
  }
}

function stopCamera() {
  if (camera && camera.getTracks) camera.getTracks().forEach((t) => t.stop());
  camera = null;
  $("camera").srcObject = null;
}

// Sends grey pictures to carryon, which looks for the code. Nothing is kept.
async function look(stream) {
  const video = $("camera"), canvas = $("frame");
  const pen = canvas.getContext("2d", { willReadFrequently: true });
  while (camera === stream && !ended) {
    const width = Math.min(FRAME_WIDTH, video.videoWidth);
    const height = Math.round(video.videoHeight * width / video.videoWidth);
    if (width > 0 && height > 0) {
      canvas.width = width;
      canvas.height = height;
      pen.drawImage(video, 0, 0, width, height);
      const colors = pen.getImageData(0, 0, width, height).data;
      const grey = new Uint8Array(width * height);
      for (let i = 0; i < grey.length; i++) {
        grey[i] = (colors[i * 4] * 2 + colors[i * 4 + 1] * 5 + colors[i * 4 + 2]) >> 3;
      }
      try {
        await call(`/frame/${width}`, grey, "application/octet-stream");
      } catch { /* The next look at the state says what happened. */ }
    }
    await sleep(120);
  }
}

function render(state) {
  $("title").textContent = state.title;
  $("text").textContent = state.text;
  problem(state.problem);
  show("show", state.view === "show");
  show("scan", state.view === "scan");
  show("ask", state.view === "ask");
  show("progress", state.view === "busy");
  show("details", Boolean(state.details));
  $("details").textContent = state.details ?? "";
  if (state.view === "show") {
    draw(state.modules);
    $("typed").textContent = state.typed;
  }
  if (state.view === "scan") startCamera(); else stopCamera();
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
  try { await call("/code", $("code").value); } catch { /* See above. */ }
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
