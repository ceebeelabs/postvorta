// The page renders the core's latest snapshot and sends commands; it computes
// no state of its own (docs/07-architecture.md, section 7). Text from the core
// or a device is only ever inserted as text.
"use strict";

const byId = (id) => document.getElementById(id);

function el(tag, text, className) {
  const made = document.createElement(tag);
  if (text !== undefined) made.textContent = text;
  if (className) made.className = className;
  return made;
}

function option(value, text) {
  const made = el("option", text);
  made.value = value;
  return made;
}

let state = null; // The latest snapshot.
let connected = false;
let stale = false; // Nothing has been heard for too long: the view may be old.
let heardAt = 0; // When the stream last said anything, by the page's clock.
// Three times the core's heartbeat of 5 s.
const STALE_MS = 15000;
let source = null;
let sending = false;
// The capture path has stopped in this run: only a restart goes on.
let pathStopped = false;
let stops = 0; // Presses of Stop on this page.
// The latest press of Stop in this tab as the core numbered it, {run_id,
// press}; empty while that is not known, and null before there is one. It is
// kept over a reload (ADR 0071).
const PRESS_KEY = "postvorta-last-stop";
let lastPress = recall();
let unanswered = null; // A command that may be sent again, as it was.
// A start the core held back with a warning, {plan, runId}, offered to be sent
// again with the operator's confirmation; null if there is none.
let offer = null;
let offerIsNew = false; // Its button is not active at once.
let edits = 0; // Changes of the plan's form.
const drawn = new Map(); // What each part of the page was last made from.

// Rebuilds a part only when what it shows changed, so that a snapshot does not
// take away what the operator is choosing.
function draw(name, from, build) {
  const key = JSON.stringify(from) ?? "";
  if (drawn.get(name) === key) return;
  drawn.set(name, key);
  build();
}

// A browser that keeps nothing must not keep the page, or Stop, from working.
function recall() {
  try {
    return JSON.parse(sessionStorage.getItem(PRESS_KEY));
  } catch {
    return null;
  }
}

function remember() {
  try {
    sessionStorage.setItem(PRESS_KEY, JSON.stringify(lastPress));
  } catch {
    // The page still knows of the press until it is reloaded.
  }
}

// ---- Commands (ADR 0009) ----

function newId() {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

// The core's first listing of the sessions has not ended.
const startingUp = () => state?.status === "starting_up";

// Nothing is sent from a view that may be old, nor while the core is starting
// up, where it would wait and be carried out later; and a prompt's button is
// not active at once.
function enable() {
  const off = !connected || stale || sending || startingUp();
  for (const id of ["resume", "skip-lights", "hold-mount", "start", "open", "list-sessions", "again"]) {
    byId(id).disabled = off;
  }
  // Stop is not among them. Start and Resume would be refused by the core.
  for (const id of ["resume", "start"]) byId(id).disabled = off || pathStopped;
  byId("start-anyway").disabled = off || pathStopped || offerIsNew;
  for (const button of answerButtons) button.disabled = off || button.isNew;
}

let answerButtons = [];
// So that a double tap does not answer the next prompt unread.
const PROMPT_DELAY_MS = 1000;

function command(type, runId, more) {
  const body = JSON.stringify({ command_id: newId(), run_id: runId, type, ...more });
  deliver({ body, type, stops, edits });
}

// There is no retry without the operator: a command that arrived late, after a
// Stop, would be taken as a new wish to go on.
async function deliver(one) {
  if (sending) return;
  sending = true;
  unanswered = null;
  withdrawOffer();
  byId("again").hidden = true;
  byId("stop-said").hidden = true;
  byId("command-said").textContent = `Sending ${one.type}…`;
  enable();
  let said;
  let again = false;
  try {
    const answer = await fetch("/api/commands", { method: "POST", body: one.body });
    const text = await answer.text();
    let reply = {};
    try { reply = JSON.parse(text); } catch { reply = { reason: text }; }
    if (answer.status === 200) {
      said = `${one.type}: done.`;
    } else if (reply.status === "needs_confirmation") {
      said = `${one.type}: nothing was started.`;
      // Not after a Stop, nor for a plan that is no longer the one typed.
      if (one.stops === stops && one.edits === edits) makeOffer(one, reply.reason);
      else said += " Press Start again to see the warning.";
    } else {
      said = `${one.type}: ${reply.status ?? answer.status}: ${reply.reason ?? "no reason given"}`;
      again = reply.status === "busy" || reply.status === "in_progress" || answer.status === 401;
      if (answer.status === 401) showLogin();
    }
  } catch {
    said = `${one.type}: no answer. It is not known whether Postvorta got the command.`;
    again = true;
  }
  sending = false;
  if (again && one.stops === stops) {
    unanswered = one;
    byId("again").hidden = false;
  }
  byId("command-said").textContent = said;
  enable();
}

async function stop() {
  stops += 1;
  const mine = stops;
  lastPress = {};
  remember();
  drawStopResult();
  unanswered = null;
  withdrawOffer();
  byId("again").hidden = true;
  const said = byId("stop-said");
  said.hidden = false;
  said.textContent = "Sending Stop…";
  // An earlier press's answer, or the lack of one, says nothing of this one.
  const say = (text) => {
    if (mine === stops) said.textContent = text;
  };
  const late = setTimeout(() => {
    say("Stop has NOT been answered. Check the equipment and stop it by hand.");
  }, 5000);
  try {
    const answer = await fetch("/api/stop", { method: "POST" });
    // Answered, however long the rest of it takes.
    clearTimeout(late);
    if (answer.status === 200) {
      say("Postvorta received Stop. This does not say that anything has stopped.");
      // Without the number the result stays marked.
      const reply = await answer.text().then(JSON.parse).catch(() => ({}));
      if (mine === stops) {
        lastPress = { run_id: reply.run_id, press: reply.press };
        remember();
      }
      drawStopResult();
    } else {
      say(`Stop was REFUSED (${answer.status}). Check the equipment and stop it by hand.`);
      if (answer.status === 401) showLogin();
    }
  } catch {
    say("Stop did NOT reach Postvorta. Check the equipment and stop it by hand.");
  }
  clearTimeout(late);
}

// The confirmation is offered only beside the warning it confirms, and sends the
// plan that was warned of.
function makeOffer(one, warning) {
  const { plan: warned, run_id: runId } = JSON.parse(one.body);
  const made = { plan: warned, runId };
  offer = made;
  offerIsNew = true;
  setTimeout(() => {
    if (offer !== made) return;
    offerIsNew = false;
    enable();
  }, PROMPT_DELAY_MS);
  byId("mismatch-text").textContent = warning;
  byId("mismatch").hidden = false;
}

function withdrawOffer() {
  offer = null;
  byId("mismatch").hidden = true;
}

function planEdited() {
  edits += 1;
  withdrawOffer();
}

// ---- The state ----

function lost(text) {
  connected = false;
  byId("link").textContent = text;
  byId("link").className = "alert";
  enable();
}

// Any message, a heartbeat included, shows that the stream is alive.
function heard() {
  heardAt = Date.now();
  if (stale) {
    stale = false;
    byId("link").className = "";
    enable();
  }
}

// A network that drops without a close leaves the stream open and silent. A
// hidden tab is not checked, as browsers slow its timers and may pause its
// stream; heardAt is left as it was, so the check on showing the tab again
// finds any real silence.
function checkStale() {
  if (document.visibilityState === "hidden") return;
  if (!connected || stale || Date.now() - heardAt <= STALE_MS) return;
  stale = true;
  const seconds = Math.round((Date.now() - heardAt) / 1000);
  byId("link").textContent = `The view is STALE: nothing has been heard from Postvorta for ${seconds} s, so what is shown may be old. Nothing can be sent from it. Trying again.`;
  byId("link").className = "alert";
  enable();
  listen();
}
setInterval(checkStale, 1000);
document.addEventListener("visibilitychange", checkStale);

function listen() {
  if (source) source.close();
  source = new EventSource("/api/events");
  source.addEventListener("alive", heard);
  source.onmessage = (event) => {
    heard();
    state = JSON.parse(event.data);
    connected = true;
    byId("link").textContent = `Connected. Last change received at ${new Date().toLocaleTimeString()}.`;
    byId("link").className = "";
    byId("login").hidden = true;
    byId("app").hidden = false;
    render();
  };
  source.onerror = () => {
    lost("Connection lost: what is shown may be old.");
    // The browser gives up after a refusal, and reconnects by itself
    // otherwise.
    if (source.readyState === EventSource.CLOSED) ask();
  };
}

// Why the stream was refused.
async function ask() {
  const abort = new AbortController();
  try {
    const answer = await fetch("/api/events", { signal: abort.signal });
    abort.abort();
    if (answer.status === 401) {
      lost("Not logged in.");
      showLogin();
      return;
    }
    if (answer.status !== 200) {
      lost(`The state cannot be read (${answer.status}). Close other tabs of this page.`);
    }
  } catch {
    lost("Postvorta does not answer: what is shown may be old.");
  }
  setTimeout(listen, 2000);
}

function showLogin() {
  byId("login").hidden = false;
}

async function logIn(event) {
  event.preventDefault();
  const token = byId("token").value.trim();
  const said = byId("login-said");
  try {
    const answer = await fetch("/api/login", { method: "POST", body: JSON.stringify(token) });
    if (answer.status !== 204) {
      said.textContent = answer.status === 401 ? "Wrong token." : `Refused (${answer.status}).`;
      return;
    }
  } catch {
    said.textContent = "Postvorta does not answer.";
    return;
  }
  said.textContent = "";
  byId("token").value = "";
  byId("login").hidden = true;
  listen();
}

// ---- Rendering ----

function words(value) {
  if (value === null || value === undefined) return "nothing";
  if (Array.isArray(value)) return value.map(words).join(", ");
  if (typeof value === "object") {
    return Object.entries(value).map(([k, v]) => `${k.replaceAll("_", " ")} ${words(v)}`).join(", ");
  }
  return String(value);
}

// A value is never shown without its state, and none is filled in.
function reading(r) {
  if (!r) return "unknown";
  if (r.state === "unknown") return `unknown (${words(r.why).replaceAll("_", " ")})`;
  if (r.state === "settled") return words(r.value);
  return `${r.state} (last reported: ${words(r.last)})`;
}

function table(headings, rows) {
  const made = el("table");
  if (headings.length) {
    const head = el("tr");
    head.append(...headings.map((h) => el("th", h)));
    made.append(head);
  }
  for (const cells of rows) {
    const row = el("tr");
    row.append(...cells.map((c) => el("td", c)));
    made.append(row);
  }
  return made;
}

// The camera's list of properties nothing is attributed to. An empty one says
// "none" only of a camera that has been heard from.
function unattributed(names, connection) {
  if (names.length) return words(names);
  return connection?.state === "unknown" ? reading(connection) : "none";
}

// A settled position is shown in the words the core wrote it in, not as its
// numbers; a busy or alerting one has them as its last report.
function readingCell(name, r, readings) {
  if (name === "unattributed") return unattributed(r, readings.connection);
  if (name === "position" && r.state === "settled") return r.value.text;
  return reading(r);
}

const readingRows = (device, readings) =>
  Object.entries(readings).map(([name, r]) => [
    `${device} ${name.replaceAll("_", " ")}`,
    readingCell(name, r, readings),
  ]);

// What became of the latest Stop the core has shown. After a press here, it is
// marked until it is that press's or a later one's (ADR 0065). Press numbers
// begin again with each run of the core.
function drawStopResult() {
  if (!state) return;
  draw("stop-result", [state.run_id, state.stop, lastPress], () => {
    const result = byId("stop-result");
    result.hidden = !state.stop;
    if (!state.stop) return;
    const current = !lastPress ||
      (lastPress.run_id === state.run_id && state.stop.press >= lastPress.press);
    const parts = [["the mount", state.stop.mount], ["PHD2", state.stop.guider]].map(([who, one]) =>
      el("p", one.state === "sending" ? `Stop is being sent to ${who}.` : one.text,
        one.state === "done" ? "warn" : "alert"));
    if (!current) {
      parts.unshift(el("p", "NOT known to be the result of your last press of Stop; it may be an earlier press's:", "alert"));
    }
    result.replaceChildren(...parts);
  });
}

// What reconcile found stopped the session: it has to be opened again.
function unresolved(snapshot) {
  return snapshot.status === "needs_resolution" || snapshot.status === "ready_to_resume";
}

function render() {
  if (offer && offer.runId !== state.run_id) withdrawOffer();
  draw("session", [state.status, state.session, state.pause, state.plan, state.unknown_steps], () => {
    const parts = [el("p", `Status: ${state.status.replaceAll("_", " ")}`, "warn")];
    parts.push(el("p", state.session ? `Session ${state.session}` : "No session is open."));
    if (state.pause) parts.push(el("p", `Paused: ${state.pause.reason}`, "alert"));
    if (state.unknown_steps.length) {
      parts.push(el("h3", "Steps with an unknown outcome"));
      parts.push(table(["Step", "What was asked"],
        state.unknown_steps.map((s) => [String(s.step), s.command])));
    }
    if (state.plan) {
      parts.push(el("h3", "Plan"));
      const rows = (state.plan.blocks ?? []).map((b, i) => [String(i + 1), words(b)]);
      if (state.plan.cooling) rows.push(["cooling", words(state.plan.cooling)]);
      parts.push(table([], rows));
    }
    byId("session").replaceChildren(...parts);
  });
  const goesOn = state.status === "paused" || state.status === "stopped";
  // A session reconcile stopped is not open: with no question left, Resume
  // opens it again (issue #410).
  byId("resume").hidden = !(goesOn || (unresolved(state) && !state.prompt));
  // How many there are is the core's word (ADR 0056).
  byId("skip-lights").hidden = !goesOn || !state.lights_to_skip;
  // Only where a mount is configured and no session is open, and not while the
  // core would refuse it for the driver's connection (ADR 0053).
  const link = state.mount.readings?.connection;
  const unlinked = link?.state === "alert" ||
    (link?.state === "settled" && link.value === "disconnected");
  const offered = (state.status === "idle" || state.status === "finished") &&
    !state.session &&
    state.mount.cutoff_running !== undefined;
  byId("hold-mount").hidden = !offered || unlinked;
  byId("hold-mount-why").hidden = !offered || !unlinked;

  // The picture is the core's, made from the committed file: reduced, stretched
  // and gray (ADR 0031). The frame's name goes into the address as text.
  draw("preview", state.preview, () => {
    const shown = state.preview;
    if (!shown) {
      byId("preview").replaceChildren(el("p", "No frame has been saved in this run."));
      return;
    }
    if (shown.state !== "ready") {
      byId("preview").replaceChildren(
        el("p", `No preview of ${shown.frame}: ${shown.why}`, "warn"));
      return;
    }
    const picture = el("img");
    picture.src = `/api/preview/${encodeURIComponent(shown.frame)}.png`;
    picture.alt = `Gray preview of ${shown.frame}`;
    picture.className = "preview";
    const label = shown.color_frame
      ? `Preview of ${shown.frame}, shown in gray: the frame is color.`
      : `Preview of ${shown.frame}, gray.`;
    byId("preview").replaceChildren(el("p", label), picture);
  });

  draw("frames", state.frames, () => {
    const saved = state.frames.filter((f) => f.state.startsWith("saved")).length;
    const wrap = el("div", undefined, "scrolls");
    wrap.append(table(["Frame", "State", "Attempts", "Detail"], state.frames.map((f) =>
      [f.id, f.state.replaceAll("_", " "), f.attempts === null ? "" : String(f.attempts), f.detail ?? ""])));
    const skipped = state.frames.filter((f) => f.state === "skipped").length;
    const said = `${saved} of ${state.frames.length} saved${skipped ? `, ${skipped} skipped` : ""}.`;
    byId("frames").replaceChildren(el("p", said), wrap);
  });

  draw("readings", state.readings, () => {
    const { camera, filter_wheel: wheel } = state.readings;
    const rows = readingRows("Camera", camera);
    if (wheel.absent_by_configuration) rows.push(["Filter wheel", "none, by the configuration"]);
    else rows.push(...readingRows("Filter wheel", wheel));
    byId("readings").replaceChildren(table([], rows));
  });

  draw("mount", state.mount, () => {
    const mount = state.mount;
    const parts = [el("p", mount.note)];
    if (mount.state) parts.push(el("p", `Mount state: ${mount.state}`, "warn"));
    if (mount.cutoff_running) {
      parts.push(el("p", `Tracking cutoff: ${mount.h_max_seconds} s past the meridian on the first side of the pier, ${mount.h_end_seconds} s on the second.`));
    }
    // With no claim on the mount there are its readings and none of PHD2's.
    const rows = [];
    if (mount.readings) rows.push(...readingRows("Mount", mount.readings));
    if (mount.guider) rows.push(...readingRows("PHD2", mount.guider));
    if (rows.length) parts.push(table([], rows));
    byId("mount").replaceChildren(...parts);
  });

  const side = state.mount.second_side;
  const awake = state.keep_awake.alert;
  const network = state.access.reachable_from_network;
  // Always in the header: whether other devices can reach the core.
  draw("reach", network, () => {
    byId("reach").textContent = network
      ? "Reachable from the network, over plain HTTP."
      : "Reachable from this Mac only.";
    byId("reach").className = network ? "warn" : "";
  });
  pathStopped = state.capture_path?.stopped === true;
  draw("alerts", [state.capture_path, network, awake, state.mount.alert, side, state.mount.cutoff, state.mount.cutoff_in_force, state.mount.cutoff_without_phd2, state.cutoff_alerts, state.data_root], () => {
    const parts = [];
    // Stays until the restart; it is not a message that scrolls away.
    if (state.capture_path?.stopped) {
      parts.push(el("p", `The capture path has stopped: ${state.capture_path.why}. Nothing more is captured: restart Postvorta to go on.`, "alert"));
    }
    // Stays until the disk answers.
    if (state.data_root?.alert) parts.push(el("p", state.data_root.alert, "alert"));
    // The operator switched this on; the token and this page travel unprotected.
    if (network) {
      parts.push(el("p", "Postvorta is reachable from the network, over plain HTTP: anyone on that network can read the token and what this page shows, and the browser sends the token cookie to every service on this name, whatever its port.", "warn"));
    }
    if (awake) parts.push(el("p", awake, "alert"));
    // That Postvorta will not stop the mount's tracking.
    if (state.mount.alert) parts.push(el("p", state.mount.alert, "alert"));
    if (state.mount.cutoff) parts.push(el("p", `Tracking cutoff: ${state.mount.cutoff}`, "alert"));
    if (state.mount.cutoff_in_force) parts.push(el("p", state.mount.cutoff_in_force, "alert"));
    if (state.mount.cutoff_without_phd2) parts.push(el("p", state.mount.cutoff_without_phd2, "alert"));
    // Its "alert" is the one above.
    if (side?.state === "watched") parts.push(el("p", side.text, "warn"));
    // Not twice: it is often the report above. The core can take the two from
    // different claims on the mount, and then both are shown.
    if (side?.state === "cut_off" && side.text !== state.mount.cutoff) {
      parts.push(el("p", side.text, "alert"));
    }
    for (const one of [...state.cutoff_alerts].reverse()) {
      parts.push(el("p", `Tracking cutoff alert ${one.number}: ${one.text}`, "alert"));
    }
    byId("alerts").replaceChildren(...parts);
  });

  drawStopResult();

  draw("prompt", [state.run_id, state.prompt?.id], () => drawPrompt(state.run_id, state.prompt));

  draw("messages", state.messages, () => {
    const wrap = el("div", undefined, "scrolls");
    wrap.append(table([], [...state.messages].reverse().map((m) => [String(m.number), m.text])));
    byId("messages").replaceChildren(wrap);
  });

  // Every one the session's journal holds, as the core gives them (ADR 0075).
  draw("answers", [state.session, state.answers], () => {
    if (!state.answers.length) {
      byId("answers").replaceChildren(el("p", state.session
        ? "No answer is recorded in this session's journal."
        : "No session is open."));
      return;
    }
    const wrap = el("div", undefined, "scrolls");
    wrap.append(table(["Accepted (UTC)", "Prompt", "Chosen", "Readings then"],
      [...state.answers].reverse()
        .map((a) => [a.at, a.prompt.replaceAll("_", " "), a.choice ?? "", a.readings])));
    byId("answers").replaceChildren(wrap);
  });

  draw("instrume", state.instrume, () => {
    byId("instrume").textContent = state.instrume === null
      ? "INSTRUME: no camera is configured."
      : `INSTRUME to be written into every frame: "${state.instrume}". This is the camera's INDI device name, as the driver is expected to send it; a nickname you gave the camera goes into your files.`;
  });

  // What a start checks each block's gain and offset against.
  const { camera_ranges: ranges, readings: { camera: { connection } } } = state;
  draw("ranges", [ranges, connection], () => {
    byId("ranges").textContent = ["gain", "offset"].map((name) => {
      const range = ranges[name];
      // "None reported" only of a camera that has been heard from.
      let said = "none reported";
      if (range) said = `${range.min} to ${range.max}`;
      else if (connection.state === "unknown") said = reading(connection);
      return `Camera's ${name} range: ${said}.`;
    }).join(" ");
  });

  draw("sessions", [state.sessions, state.session, startingUp()], () => {
    // null: not listed yet, or the folder could not be listed. Neither is that
    // it is empty.
    let unlisted = "The sessions on disk could not be listed; Messages says why. There may be some.";
    if (startingUp()) unlisted = "The sessions on disk are still being listed.";
    byId("sessions-said").textContent = state.sessions === null ? unlisted : "";
    byId("list-sessions").hidden = state.sessions !== null || startingUp();
    const sessions = state.sessions ?? [];
    const select = byId("sessions");
    const chosen = select.value;
    select.replaceChildren(option("", "choose…"), ...[...sessions].reverse().map((id) => option(id, id)));
    const keep = unresolved(state) ? state.session : chosen;
    select.value = sessions.includes(keep) ? keep : "";
  });
  enable();
}

// The buttons answer the prompt that was drawn, in the run it was drawn from.
function drawPrompt(runId, prompt) {
  answerButtons = [];
  byId("prompt").hidden = !prompt;
  if (!prompt) return;
  byId("prompt-text").textContent = prompt.text;
  byId("finding-note").hidden = prompt.kind !== "finding";
  const parts = [];
  let choice = null;
  const pick = (label, values) => {
    choice = el("select");
    choice.append(option("", "choose…"), ...values.map((v) => option(v, v)));
    const wrap = el("label", `${label} `);
    wrap.append(choice);
    parts.push(wrap);
  };
  let label = "Confirm";
  let key = null;
  if (prompt.kind === "target") {
    if (prompt.pier_side) parts.push(el("p", `Expected pier side: ${prompt.pier_side}`));
    else { key = "pier_side"; pick("Pier side you expect", ["east", "west"]); }
  } else if (prompt.kind === "retake") {
    key = "frame";
    label = "Take this frame again";
    pick("Frame", prompt.frames);
  } else if (prompt.kind === "finding") {
    label = "Record this decision";
  } else if (prompt.kind === "unknown_step") {
    label = "Treat the step as not done";
  } else if (prompt.kind === "flip") {
    label = "Flip the mount";
  }
  const button = el("button", label);
  button.type = "button";
  button.addEventListener("click", () => {
    if (key && !choice.value) {
      byId("command-said").textContent = "Choose a value first.";
      return;
    }
    command(prompt.answer, runId, { prompt_id: prompt.id, ...(key ? { [key]: choice.value } : {}) });
  });
  button.isNew = true;
  setTimeout(() => {
    button.isNew = false;
    enable();
  }, PROMPT_DELAY_MS);
  answerButtons.push(button);
  parts.push(button);
  byId("prompt-answer").replaceChildren(...parts);
}

// ---- The plan ----

const FIELDS = [
  ["target", "Target name", "light"],
  ["ra", "RA, hours, h:m:s or 5h34m32s (J2000)", "light"],
  ["dec", "Dec, degrees, d:m:s or -5°23′28″ (J2000)", "light"],
  ["filter_slot", "Filter slot", "light"],
  ["dither_every", "Dither every N lights", "light"],
  ["seconds", "Exposure, s", "all"],
  ["count", "Count", "all"],
  ["gain", "Gain", "all"],
  ["offset", "Offset", "all"],
];

const blocks = [];

function addBlock() {
  const box = el("fieldset");
  const type = el("select");
  type.append(option("light", "light"), option("dark", "dark"), option("bias", "bias"));
  const inputs = {};
  const lightOnly = [];
  const kind = el("label", "Frames ");
  kind.append(type);
  box.append(kind);
  for (const [name, text, used] of FIELDS) {
    const label = el("label", `${text} `);
    inputs[name] = el("input");
    label.append(inputs[name]);
    box.append(label);
    if (used === "light") lightOnly.push(label);
  }
  const remove = el("button", "Remove");
  remove.type = "button";
  const block = { box, type, inputs };
  remove.addEventListener("click", () => {
    blocks.splice(blocks.indexOf(block), 1);
    byId("blocks").replaceChildren(...blocks.map((b) => b.box));
    planEdited();
  });
  type.addEventListener("change", () => {
    for (const label of lightOnly) label.hidden = type.value !== "light";
  });
  box.append(remove);
  type.value = "light";
  blocks.push(block);
  byId("blocks").append(box);
}

// An empty or mistyped field is never read as a number: Number("") is 0.
function number(text, what, whole) {
  const form = whole ? /^[+-]?\d+$/ : /^[+-]?(\d+(\.\d*)?|\.\d+)$/;
  const typed = text.trim();
  if (!form.test(typed)) {
    throw new Error(`${what}: ${typed === "" ? "is empty" : `"${typed}" is not a ${whole ? "whole number" : "decimal number"}`}`);
  }
  return Number(typed);
}

// The parts of a position written with marks, each part followed by its own:
// h, m and s for hours; degree, minute and second marks for degrees (' and ",
// the prime signs, or the closing curly quotes ’ and ” that a keyboard may put
// for ' and "). null if the text is not written that way. Hours never take
// degree marks, which would be wrong by a factor of 15.
function marked(text, hours) {
  const [first, second, third] = hours ? ["h", "m", "s"] : ["°", "['′’]", '["″”]'];
  const part = "(\\d+(?:\\.\\d*)?|\\.\\d+)\\s*";
  const form = new RegExp(`^${part}${first}(?:\\s*${part}${second}(?:\\s*${part}${third})?)?$`);
  const found = form.exec(text);
  return found && found.slice(1).filter((one) => one !== undefined);
}

// A coordinate typed as decimal, or as sexagesimal parts with marks or split
// by colons or spaces: "5h34m32s", "-5° 23′ 28.5″", "5:34:32", "-5 23 28.5",
// "12:30". A sign applies to the whole value, so "-0:30:00" is below zero.
// Minutes and seconds are below 60 and only the last part may have a fraction.
// Hours are 0 up to 24 and degrees are -90 to 90 for sexagesimal and marked
// values; a plain decimal is read as it always was.
function coordinate(text, what, hours) {
  const typed = text.trim();
  const wrong = (why) => new Error(`${what}: "${typed}" ${why}`);
  const sign = /^[+-]/.test(typed) ? typed[0] : "";
  const unsigned = typed.slice(sign.length);
  const withMarks = marked(unsigned, hours);
  if (!withMarks && !/[\s:]/.test(typed)) return number(typed, what, false);
  const parts = withMarks ?? unsigned.split(/\s*:\s*|\s+/);
  if (!withMarks && (parts.length < 2 || parts.length > 3)) {
    throw wrong("needs hours or degrees, minutes and seconds");
  }
  if (hours && sign !== "") throw wrong("has a sign: hours are 0 to 24");
  let value = 0;
  parts.forEach((part, index) => {
    const last = index === parts.length - 1;
    if (!(last ? /^(\d+(\.\d*)?|\.\d+)$/ : /^\d+$/).test(part)) {
      throw wrong(last ? "is not a number in its last part" : "has a part that is not a whole number");
    }
    const amount = Number(part);
    if (index > 0 && amount >= 60) throw wrong("has minutes or seconds of 60 or more");
    value += amount / 60 ** index;
  });
  if (hours ? value >= 24 : value > 90) throw wrong(hours ? "is not below 24 hours" : "is beyond 90 degrees");
  return sign === "-" ? -value : value;
}

function plan() {
  const target = byId("cooling-target").value.trim();
  const tolerance = byId("cooling-tolerance").value.trim();
  const cooling = target === "" && tolerance === "" ? null : {
    target_celsius: number(target, "Cooling target", false),
    tolerance_celsius: number(tolerance, "Cooling tolerance", false),
  };
  if (!blocks.length) throw new Error("The plan has no block.");
  return {
    cooling,
    blocks: blocks.map(({ type, inputs }, index) => {
      const at = `Block ${index + 1}`;
      const text = (name) => inputs[name].value.trim();
      const made = {
        type: type.value,
        seconds: number(text("seconds"), `${at}, exposure`, false),
        count: number(text("count"), `${at}, count`, true),
        gain: number(text("gain"), `${at}, gain`, true),
        offset: number(text("offset"), `${at}, offset`, true),
      };
      if (type.value !== "light") return made;
      made.target = text("target");
      if (text("filter_slot") !== "") made.filter_slot = number(text("filter_slot"), `${at}, filter slot`, true);
      if (text("dither_every") !== "") made.dither_every = number(text("dither_every"), `${at}, dither`, true);
      if (text("ra") !== "" || text("dec") !== "") {
        made.position = {
          ra_hours: coordinate(text("ra"), `${at}, RA`, true),
          dec_degrees: coordinate(text("dec"), `${at}, Dec`, false),
        };
      }
      return made;
    }),
  };
}

function start() {
  if (!connected || sending) return;
  let made;
  try {
    made = plan();
  } catch (error) {
    byId("plan-said").textContent = error.message;
    return;
  }
  byId("plan-said").textContent = "";
  command("start", state.run_id, { plan: made });
}

byId("stop").addEventListener("click", stop);
byId("login").addEventListener("submit", logIn);
// Only the button starts a session: Enter in a field must not.
byId("plan").addEventListener("submit", (event) => event.preventDefault());
byId("start").addEventListener("click", start);
byId("add-block").addEventListener("click", () => {
  addBlock();
  planEdited();
});
for (const kind of ["input", "change"]) byId("plan").addEventListener(kind, planEdited);
byId("start-anyway").addEventListener("click", () => {
  if (offer) {
    command("start", offer.runId, { plan: offer.plan, confirm_calibration_mismatch: true });
  }
});
byId("again").addEventListener("click", () => {
  if (unanswered) deliver(unanswered);
});
byId("resume").addEventListener("click", () =>
  command("resume", state.run_id, unresolved(state) ? { session: state.session } : {}));
byId("skip-lights").addEventListener("click", () =>
  command("skip_lights", state.run_id, { session: state.session }));
byId("hold-mount").addEventListener("click", () => command("mount", state.run_id, {}));
byId("list-sessions").addEventListener("click", () =>
  command("list_sessions", state.run_id, {}));
byId("open").addEventListener("click", () => {
  const session = byId("sessions").value;
  if (session) command("resume", state.run_id, { session });
});
addBlock();
enable();
listen();
