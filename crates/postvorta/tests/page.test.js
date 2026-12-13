// Runs the page's script (ADR 0060): `node --test` on this file, with nothing
// installed. The document, the event stream, fetch, the clock, the timers and
// the tab's storage are stand-ins written here, so this shows what the script
// does with them, not what a browser does.
"use strict";

const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { test } = require("node:test");
const vm = require("node:vm");

const ui = (name) => readFileSync(join(__dirname, "..", "ui", name), "utf8");
const BUTTONS = ["resume", "skip-lights", "hold-mount", "start", "open", "list-sessions", "again", "start-anyway"];

class Element {
  constructor(tag) {
    Object.assign(this, { tag, textContent: "", className: "", value: "", type: "" });
    Object.assign(this, { hidden: false, disabled: false, children: [], listeners: {} });
  }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  addEventListener(name, listener) { this.listeners[name] = listener; }
  // As in a browser, a disabled button takes no click.
  click() { if (!this.disabled) this.listeners.click(); }
}

// What a browser keeps for one tab, over its reloads.
function tabStorage() {
  const items = new Map();
  return {
    getItem: (key) => (items.has(key) ? items.get(key) : null),
    setItem: (key, value) => { items.set(key, String(value)); },
  };
}

// A page that has loaded, with the ids and `hidden` marks of index.html, in a
// new tab unless it is given the storage of one.
function load(sessionStorage = tabStorage()) {
  const byId = new Map();
  for (const [markup, tag, id] of ui("index.html").matchAll(/<(\w+)\b[^>]*?\bid="([^"]+)"[^>]*>/g)) {
    const element = new Element(tag);
    element.hidden = /\shidden[\s>]/.test(markup);
    byId.set(id, element);
  }

  let now = 0;
  let timers = [];
  const after = (run, delay, every) => {
    const timer = { run, at: now + delay, every };
    timers.push(timer);
    return timer;
  };
  // Moves the clock on, running each timer as it falls due.
  const advance = (milliseconds) => {
    const end = now + milliseconds;
    for (;;) {
      const next = timers.filter((t) => t.at <= end).sort((a, b) => a.at - b.at)[0];
      if (!next) break;
      now = next.at;
      if (next.every) next.at += next.every;
      else timers = timers.filter((t) => t !== next);
      next.run();
    }
    now = end;
  };

  const streams = [];
  class EventSource {
    static CLOSED = 2;
    constructor() {
      Object.assign(this, { readyState: 1, listeners: {} });
      streams.push(this);
    }
    addEventListener(name, listener) { this.listeners[name] = listener; }
    close() { this.readyState = EventSource.CLOSED; }
  }

  // Each request waits until the test answers it.
  const requests = [];
  const fetch = (path, options = {}) => new Promise((resolve, reject) => {
    requests.push({
      path,
      method: options.method,
      body: options.body,
      answer: (status, reply = {}) =>
        resolve({ status, text: async () => JSON.stringify(reply) }),
      fail: () => reject(new TypeError("no answer")),
    });
  });

  let visibility = "visible";
  const documentListeners = {};
  const context = vm.createContext({
    document: {
      get visibilityState() { return visibility; },
      addEventListener: (name, listener) => { documentListeners[name] = listener; },
      getElementById: (id) => {
        assert.ok(byId.has(id), `index.html has no id ${id}`);
        return byId.get(id);
      },
      createElement: (tag) => new Element(tag),
    },
    Date: class extends Date {
      static now() { return now; }
    },
    setTimeout: (run, delay) => after(run, delay),
    setInterval: (run, delay) => after(run, delay, delay),
    clearTimeout: (timer) => { timers = timers.filter((t) => t !== timer); },
    EventSource,
    AbortController,
    sessionStorage,
    crypto: globalThis.crypto,
    fetch,
  });
  vm.runInContext(ui("app.js"), context, { filename: "app.js" });

  const page = {
    advance,
    // The tab is hidden or shown again.
    visibility: (state) => { visibility = state; documentListeners.visibilitychange(); },
    streams,
    requests,
    el: (id) => byId.get(id),
    run: (code) => vm.runInContext(code, context),
    stream: () => streams.at(-1),
    // The core sends a snapshot, or a heartbeat.
    say: (more) => page.stream().onmessage({ data: JSON.stringify(snapshot(more)) }),
    alive: () => page.stream().listeners.alive(),
    off: () => BUTTONS.filter((id) => byId.get(id).disabled),
    // Lets an answered request be taken in.
    settle: () => new Promise((resolve) => setImmediate(resolve)),
  };
  return page;
}

// States the core sent, one of each name. api_mount.rs records them against
// the fakes, says there how each is reached, and fails when the core's state no
// longer has their shape:
// bare: before any session, with no wheel and no mount
// asking, stopped: at the cover's question after a light, and after Stop there
// finding, retake: a saved frame removed from the disk, with no mount
// path_stopped: a filter move that was never answered
// target, unresolved: a target to approve, and its go-to left with no outcome
// flip: past the meridian on the first side of the pier
// cut_off: cut off with no session and no PHD2
// in_force: a finished sequence with an earlier cutoff in force
// limits, second_side, second_side_cut_off: with no session, the limits to
// approve, then tracking on the second side of the pier, then cut off there
const REAL = JSON.parse(
  readFileSync(join(__dirname, "fixtures", "page-snapshots.json"), "utf8"));

const kind = (value) => (Array.isArray(value) ? "array" : typeof value);

// Fails if `said` has a member, or a kind of value, that the core's states do
// not have at that place. `real` is what they have there. Where they have
// nothing but null, or an empty list, nothing is known to compare with.
function likeTheCores(said, real, path) {
  const examples = real.filter((one) => one !== null);
  if (said === null || said === undefined || !examples.length) return;
  assert.ok(examples.some((one) => kind(one) === kind(said)),
    `the core's states have no ${kind(said)} at ${path}`);
  if (Array.isArray(said)) {
    const items = examples.filter(Array.isArray).flat();
    said.forEach((one) => likeTheCores(one, items, `${path}[]`));
  } else if (typeof said === "object") {
    const objects = examples.filter((one) => kind(one) === "object");
    // They need not have a reading in each of its states: the other forms'
    // members are pinned by the tests in snapshot.rs.
    const reading = objects.some((one) => "why" in one || "property" in one);
    for (const [name, value] of Object.entries(said)) {
      if (reading && (name === "why" || name === "last")) continue;
      const having = objects.filter((one) => Object.hasOwn(one, name));
      assert.ok(having.length, `the core's states have no ${path}.${name}`);
      likeTheCores(value, having.map((one) => one[name]), `${path}.${name}`);
    }
  }
}

// The core's first state, with what a test says in place of its members.
function snapshot(more = {}) {
  likeTheCores(more, Object.values(REAL), "state");
  return { ...REAL.bare, run_id: "run", ...more };
}

// The cells of the readings table, by row name.
const readingCells = (page) => Object.fromEntries(
  page.el("readings").children[0].children.map((row) => row.children.map((c) => c.textContent)));

// ---- The core's own states ----

const texts = (element) => [element.textContent, ...element.children.flatMap(texts)];

function shown(name) {
  const page = load();
  page.stream().onmessage({ data: JSON.stringify(REAL[name]) });
  return { page, said: (id) => texts(page.el(id)).filter(Boolean), core: REAL[name] };
}

test("the page shows the core's state from before any session", () => {
  const { page, said, core } = shown("bare");
  assert.ok(said("session").includes("No session is open."));
  assert.ok(said("readings").includes("none, by the configuration"));
  assert.ok(said("readings").includes("unknown (never reported)"));
  assert.ok(said("mount").includes(core.mount.note));
  assert.equal(page.el("prompt").hidden, true);
  assert.equal(page.el("stop-result").hidden, true);
});

test("the page shows the core's state at a question", () => {
  const { page, said, core } = shown("asking");
  assert.ok(said("session").includes(`Session ${core.session}`));
  assert.ok(said("session").includes(`Paused: ${core.pause.reason}`));
  assert.ok(said("frames").includes("1 of 2 saved."));
  assert.ok(said("preview").includes(`Preview of ${core.preview.frame}, gray.`));
  assert.ok(said("readings").includes("Red, Green, Blue"));
  assert.ok(said("mount").includes(core.mount.readings.position.value.text));
  assert.ok(said("mount").includes(core.mount.guider.state.value));
  assert.ok(said("messages").includes(core.messages.at(-1).text));
  assert.equal(page.el("prompt-text").textContent, core.prompt.text);
  assert.equal(page.el("resume").hidden, false);
  assert.equal(page.el("skip-lights").hidden, true);
  page.advance(1000);
  answerButton(page).click();
  const { type, run_id, prompt_id } = sent(page);
  assert.deepEqual([type, run_id, prompt_id],
    [core.prompt.answer, core.run_id, core.prompt.id]);
});

test("the page shows the core's result of a Stop", () => {
  const { page, said, core } = shown("stopped");
  assert.deepEqual(said("stop-result"), [core.stop.mount.text, core.stop.guider.text]);
  assert.equal(page.el("prompt").hidden, true);
});

// The alerts the page shows, in order.
const alertTexts = (page) => page.el("alerts").children.map((child) => child.textContent);

// Presses the prompt's button once it is on, and gives what was sent.
function answer(page) {
  page.advance(1000);
  answerButton(page).click();
  return sent(page);
}

// What an answer to `core`'s prompt says, whatever else it carries.
const answerTo = (core) => ({
  type: core.prompt.answer, run_id: core.run_id, prompt_id: core.prompt.id,
});
const answered = ({ command_id, ...rest }) => rest;

test("the page shows the core's finding, with the frame's detail", () => {
  const { page, said, core } = shown("finding");
  assert.equal(page.el("prompt-text").textContent, core.prompt.text);
  assert.equal(page.el("finding-note").hidden, false);
  assert.ok(said("frames").includes(core.frames[0].detail));
  assert.ok(said("session").includes("cooling"));
  assert.equal(answerButton(page).textContent, "Record this decision");
  assert.deepEqual(answered(answer(page)), answerTo(core));
});

test("the page offers the frames of the core's retake, and sends the one chosen", () => {
  const { page, core } = shown("retake");
  assert.equal(readingCells(page)["Camera unattributed"], core.readings.camera.unattributed[0]);
  const choice = page.el("prompt-answer").children[0].children[0];
  assert.deepEqual(choice.children.map((one) => one.value), ["", ...core.prompt.frames]);
  assert.equal(page.el("finding-note").hidden, true);
  page.advance(1000);
  answerButton(page).click();
  assert.equal(page.requests.length, 0);
  choice.value = core.prompt.frames[0];
  assert.deepEqual(answered(answer(page)), { ...answerTo(core), frame: core.prompt.frames[0] });
});

test("the page says why the core's capture path has stopped", () => {
  const { page, core } = shown("path_stopped");
  assert.ok(alertTexts(page)[0].includes(core.capture_path.why));
  assert.equal(page.el("resume").disabled, true);
  assert.equal(page.el("start").disabled, true);
});

test("the page shows the core's target, and that the Mac is not kept awake", () => {
  const { page, said, core } = shown("target");
  assert.ok(said("prompt-answer").includes(`Expected pier side: ${core.prompt.pier_side}`));
  assert.ok(alertTexts(page).includes(core.keep_awake.alert));
  assert.deepEqual(answered(answer(page)), answerTo(core));
});

test("the page lists the core's step with an unknown outcome", () => {
  const { page, said, core } = shown("unresolved");
  assert.ok(said("session").includes(core.unknown_steps[0].command));
  assert.ok(alertTexts(page).includes(core.mount.alert));
  assert.equal(page.el("resume").hidden, true);
  assert.equal(answerButton(page).textContent, "Treat the step as not done");
  assert.deepEqual(answered(answer(page)), answerTo(core));
});

test("the page offers the core's flip", () => {
  const { page, core } = shown("flip");
  assert.equal(page.el("prompt-text").textContent, core.prompt.text);
  assert.equal(answerButton(page).textContent, "Flip the mount");
  assert.deepEqual(answered(answer(page)), answerTo(core));
});

test("the page shows the core's cutoff, its alerts and the missing PHD2", () => {
  const { page, core } = shown("cut_off");
  assert.deepEqual(alertTexts(page), [
    `Tracking cutoff: ${core.mount.cutoff}`,
    core.mount.cutoff_without_phd2,
    ...[...core.cutoff_alerts].reverse().map((one) => `Tracking cutoff alert ${one.number}: ${one.text}`),
  ]);
});

test("the page says that an earlier cutoff of the core's is in force", () => {
  const { page, core } = shown("in_force");
  assert.ok(alertTexts(page).includes(core.mount.cutoff_in_force));
});

// Issue #283.
test("the page asks to approve the core's cutoff limits", () => {
  const { page, core } = shown("limits");
  assert.equal(page.el("prompt").hidden, false);
  assert.equal(page.el("prompt-text").textContent, core.prompt.text);
  assert.match(core.prompt.text, /900 s .*meridian\.h_max_seconds.*3600 s .*meridian\.h_end_seconds/);
  assert.equal(answerButton(page).textContent, "Confirm");
  assert.deepEqual(answered(answer(page)), answerTo(core));
});

test("the page shows the core's second-side status", () => {
  const { page, core } = shown("second_side");
  const line = page.el("alerts").children
    .find((child) => child.textContent === core.mount.second_side.text);
  assert.equal(line.className, "warn");
  assert.match(line.textContent, /hour angle \d+ h \d\d min, .* limit at \d+ h \d\d min: .* begins in \d+ h \d\d min$/);
});

// Issue #537: the core gives the report both as the cutoff and as the
// second-side status.
test("the page shows the core's second-side cutoff once, with no sequence running", () => {
  const { page, core } = shown("second_side_cut_off");
  assert.equal(core.session, null);
  assert.equal(core.mount.second_side.text, core.mount.cutoff);
  assert.deepEqual(alertTexts(page), [
    `Tracking cutoff: ${core.mount.cutoff}`,
    ...[...core.cutoff_alerts].reverse().map((one) => `Tracking cutoff alert ${one.number}: ${one.text}`),
  ]);
});

// The core can take the two from different claims on the mount.
test("the page keeps a second-side cutoff that the cutoff's report does not say", () => {
  const page = load();
  const { mount } = REAL.second_side_cut_off;
  const other = REAL.cut_off.mount.cutoff;
  page.say({ mount: { ...mount, cutoff: other } });
  assert.deepEqual(alertTexts(page), [`Tracking cutoff: ${other}`, mount.second_side.text]);
});

test("a test cannot say what the core's states do not have", () => {
  assert.throws(() => snapshot({ sesion: "s1" }), /no state\.sesion/);
  assert.throws(() => snapshot({ mount: { note: "", cutoff: null, tracking: "on" } }),
    /no state\.mount\.tracking/);
  assert.throws(() => snapshot({ prompt: { id: 7 } }), /no number at state\.prompt\.id/);
});

// Issue #297: the first listing of the sessions has not ended.
test("the page says the core is starting up, and sends no command then", () => {
  const page = load();
  page.say({ status: "starting_up", sessions: null });
  assert.ok(texts(page.el("session")).includes("Status: starting up"));
  assert.equal(page.el("sessions-said").textContent,
    "The sessions on disk are still being listed.");
  assert.deepEqual(page.off(), BUTTONS);
  page.el("stop").click();
  assert.equal(page.requests.at(-1).path, "/api/stop");

  // A listing that failed gives the same list, `null`, and is not one under way.
  page.say({ status: "idle", sessions: null });
  assert.match(page.el("sessions-said").textContent, /could not be listed/);
  assert.deepEqual(page.off(), []);
});

// Issue #523: after a listing that failed, the page can ask for another.
test("the page offers to list the sessions again only after a listing failed", () => {
  const page = load();
  const button = page.el("list-sessions");
  assert.equal(button.hidden, true);
  page.say({ status: "starting_up", sessions: null });
  assert.equal(button.hidden, true);
  page.say({ status: "idle", sessions: null });
  assert.equal(button.hidden, false);
  button.click();
  const sent = JSON.parse(page.requests[0].body);
  assert.deepEqual([sent.type, sent.run_id], ["list_sessions", "run"]);
  assert.deepEqual(Object.keys(sent).sort(), ["command_id", "run_id", "type"]);
  // None is a list, and so is one with sessions.
  page.say({ status: "idle", sessions: [] });
  assert.equal(button.hidden, true);
});

// Issue #462: beside the plan, from the core's word and nothing filled in.
const ranges = (page) => page.el("ranges").textContent;

test("the page shows the camera's gain and offset ranges where the plan is typed", () => {
  assert.match(ui("index.html"), /<form id="plan"[\s\S]*id="ranges"[\s\S]*id="blocks"/);
  assert.equal(ranges(shown("asking").page),
    "Camera's gain range: 0 to 600. Camera's offset range: 0 to 100.");
  assert.equal(ranges(shown("bare").page),
    "Camera's gain range: unknown (never reported). Camera's offset range: unknown (never reported).");
});

test("a range the camera does not report is not filled in", () => {
  const page = load();
  const connection = { state: "settled", property: "ok", value: "connected" };
  const readings = { ...REAL.asking.readings, camera: { ...REAL.asking.readings.camera, connection } };
  page.say({ readings, camera_ranges: { gain: { min: -25, max: 25.5 }, offset: null } });
  assert.equal(ranges(page),
    "Camera's gain range: -25 to 25.5. Camera's offset range: none reported.");
  // A lost connection takes the ranges with it.
  const lost = { ...readings, camera: { ...readings.camera, connection: { state: "unknown", why: "connection_lost" } } };
  page.say({ readings: lost, camera_ranges: { gain: null, offset: null } });
  assert.equal(ranges(page),
    "Camera's gain range: unknown (connection lost). Camera's offset range: unknown (connection lost).");
});

test("nothing unattributed is said as none, and not claimed of an unknown camera", () => {
  const page = load();
  const readings = (connection, unattributed) => ({
    readings: { camera: { connection, unattributed }, filter_wheel: { absent_by_configuration: true } },
  });
  const connected = { state: "settled", value: "connected" };
  page.say(readings(connected, []));
  assert.equal(readingCells(page)["Camera unattributed"], "none");
  page.say(readings(connected, ["DRIVER_ADDED", "OTHER"]));
  assert.equal(readingCells(page)["Camera unattributed"], "DRIVER_ADDED, OTHER");
  page.say(readings({ state: "unknown", why: "connection_lost" }, []));
  assert.equal(readingCells(page)["Camera unattributed"], "unknown (connection lost)");
});

test("the mount's settled position is shown in the core's words", () => {
  const page = load();
  const words = "RA 11h 01m 57s, Dec -05° 23′ 42″ of date";
  const position = (reading) => {
    page.say({ mount: { note: "", readings: { position: reading } } });
    const cells = page.el("mount").children.at(-1).children
      .map((row) => row.children.map((c) => c.textContent));
    return Object.fromEntries(cells)["Mount position"];
  };
  const value = { ra_hours: 11.032532474279535, dec_degrees: -5.3951, text: words };
  assert.equal(position({ state: "settled", property: "ok", value }), words);
  assert.equal(position({ state: "busy", last: words }), `busy (last reported: ${words})`);
  assert.equal(position({ state: "unknown", why: "connection_lost" }), "unknown (connection lost)");
});

const FLIP = { id: "p7", kind: "flip", answer: "confirm", text: "Flip?" };
const answerButton = (page) => page.el("prompt-answer").children.at(-1);

// ---- The command buttons ----

test("nothing can be sent before the core has been heard", () => {
  const page = load();
  assert.deepEqual(page.off(), BUTTONS);
  page.el("start").click();
  page.el("resume").click();
  assert.equal(page.requests.length, 0);
});

test("the buttons are on while the view is current, and off once it is lost", () => {
  const page = load();
  page.say();
  assert.deepEqual(page.off(), []);
  page.stream().onerror();
  assert.deepEqual(page.off(), BUTTONS);
  assert.equal(page.el("stop").disabled, false);
});

test("the buttons are off while a command is being sent", async () => {
  const page = load();
  page.say({ status: "paused", session: "s1" });
  page.el("resume").click();
  assert.equal(page.requests.length, 1);
  assert.equal(JSON.parse(page.requests[0].body).type, "resume");
  assert.deepEqual(page.off(), BUTTONS);
  page.say({ status: "paused", session: "s1", messages: [{ number: 1, text: "x" }] });
  assert.deepEqual(page.off(), BUTTONS);
  page.requests[0].answer(200);
  await page.settle();
  assert.deepEqual(page.off(), []);
});

test("a stopped capture path keeps Start and Resume off, and Stop on", () => {
  const page = load();
  page.say({ capture_path: { stopped: true, why: "a test" } });
  assert.deepEqual(page.off(), ["resume", "start", "start-anyway"]);
  assert.equal(page.el("stop").disabled, false);
});

test("a cutoff with no PHD2 connection is said among the alerts", () => {
  const page = load();
  const text = "The tracking cutoff has no connection to PHD2";
  const alerts = () => page.el("alerts").children.map((child) => child.textContent);
  page.say({ mount: { note: "", cutoff_without_phd2: text } });
  assert.deepEqual(alerts(), [text]);
  page.say({ mount: { note: "", cutoff_without_phd2: null } });
  assert.deepEqual(alerts(), []);
});

// Issue #558.
test("a disk that does not answer is said among the alerts until it answers", () => {
  const page = load();
  const text = "The disk is not answering";
  const alerts = () => page.el("alerts").children.map((child) => child.textContent);
  page.say({ data_root: { alert: text } });
  assert.deepEqual(alerts(), [text]);
  page.say({ data_root: { alert: null } });
  assert.deepEqual(alerts(), []);
});

test("a new prompt's button is held back for a second", () => {
  const page = load();
  page.say({ prompt: FLIP });
  const button = answerButton(page);
  page.advance(999);
  // A heartbeat or another snapshot does not turn it on early.
  page.alive();
  page.say({ prompt: FLIP, instrume: "camera" });
  assert.equal(button.disabled, true);
  button.click();
  assert.equal(page.requests.length, 0);
  page.advance(1);
  assert.equal(button.disabled, false);
  button.click();
  const sent = JSON.parse(page.requests[0].body);
  assert.deepEqual([sent.type, sent.run_id, sent.prompt_id], ["confirm", "run", "p7"]);
});

test("a prompt's button stays off after its second while the view is lost", () => {
  const page = load();
  page.say({ prompt: FLIP });
  page.stream().onerror();
  page.advance(1000);
  assert.equal(answerButton(page).disabled, true);
  answerButton(page).click();
  assert.equal(page.requests.length, 0);
});

// ---- The stale view ----

test("a quiet stream is shown as stale after 15 s, and nothing is sent from it", () => {
  const page = load();
  page.say({ prompt: FLIP });
  const first = page.stream();
  page.advance(15000);
  assert.deepEqual(page.off(), []);
  assert.equal(page.streams.length, 1);
  page.advance(1000);
  assert.match(page.el("link").textContent, /^The view is STALE: .* for 16 s,/);
  assert.equal(page.el("link").className, "alert");
  assert.deepEqual(page.off(), BUTTONS);
  assert.equal(answerButton(page).disabled, true);
  assert.equal(page.el("stop").disabled, false);
  // A new stream is opened, once.
  assert.equal(page.streams.length, 2);
  assert.equal(first.readyState, 2);
  page.advance(60000);
  assert.equal(page.streams.length, 2);
});

test("a hidden tab is not checked, and is checked at once when shown", () => {
  const page = load();
  page.say();
  page.visibility("hidden");
  page.advance(60000);
  assert.equal(page.el("link").className, "");
  assert.deepEqual(page.off(), []);
  assert.equal(page.streams.length, 1);
  page.visibility("visible");
  assert.match(page.el("link").textContent, /^The view is STALE: .* for 60 s,/);
  assert.deepEqual(page.off(), BUTTONS);
  assert.equal(page.streams.length, 2);
});

test("a message heard while the tab is hidden keeps the view clear on showing it", () => {
  const page = load();
  page.say();
  page.visibility("hidden");
  page.advance(40000);
  page.alive();
  page.visibility("visible");
  assert.equal(page.el("link").className, "");
  assert.deepEqual(page.off(), []);
  page.advance(15000);
  assert.equal(page.el("link").className, "");
  page.advance(1000);
  assert.equal(page.el("link").className, "alert");
});

test("a heartbeat keeps the view current, and one ends the warning", () => {
  const page = load();
  page.say();
  for (let beat = 0; beat < 5; beat += 1) {
    page.advance(5000);
    page.alive();
  }
  assert.deepEqual(page.off(), []);
  assert.equal(page.streams.length, 1);
  page.advance(16000);
  assert.deepEqual(page.off(), BUTTONS);
  page.alive();
  assert.deepEqual(page.off(), []);
  assert.equal(page.el("link").className, "");
});

// ---- The positions ----

const read = (page, text, hours) =>
  page.run(`coordinate(${JSON.stringify(text)}, "At", ${hours})`);

function reads(hours, cases) {
  const page = load();
  for (const [text, value] of cases) {
    const got = read(page, text, hours);
    assert.ok(Math.abs(got - value) < 1e-9, `${text}: ${got}, not ${value}`);
  }
}

function refuses(hours, cases) {
  const page = load();
  for (const text of cases) {
    assert.throws(() => read(page, text, hours), /At: /, text);
  }
}

const RA = 5 + 34 / 60 + 32 / 3600;
const DEC = -(5 + 23 / 60 + 28.5 / 3600);

test("a position is read as decimal or sexagesimal", () => {
  reads(true, [["5.5756", 5.5756], [" 5:34:32 ", RA], ["5 34 32", RA], ["12:30", 12.5]]);
  reads(false, [["-5.391", -5.391], ["+22", 22], ["-5 23 28.5", DEC], ["-0:30:00", -0.5], ["90:00", 90]]);
});

test("a position is read with h, m and s or with degree marks", () => {
  reads(true, [
    ["5h34m32s", RA], ["5h 34m 32s", RA], ["5 h 34 m 32 s", RA],
    ["12h30m", 12.5], ["5h", 5], ["5.5h", 5.5], ["23h59m59.9s", 24 - 0.1 / 3600],
  ]);
  reads(false, [
    ["-5°23′28.5″", DEC], [`-5° 23' 28.5"`, DEC], ["-0°30′", -0.5],
    ["+22°", 22], ["-5.4°", -5.4], ["90°00′00″", 90],
    // The curly quotes ’ and ”, alone or mixed with the other marks.
    ["-5°23’28.5”", DEC], [" -5° 23’ 28.5” ", DEC], [`-5° 23’ 28.5"`, DEC],
    ["-5° 23′ 28.5”", DEC], ["-0°30’", -0.5],
  ]);
});

test("what is not clearly a position is refused", () => {
  const both = ["", "x", "5:", "1:2:3:4", "5:60", "5:30.5:00"];
  refuses(true, [
    ...both, "-5:00", "24:00",
    // Degree marks on hours would be off by a factor of 15.
    "5°", "5°34′32″", "5h34′32″", "5°34’32”", "5h34’32”",
    "-5h", "24h", "5h60m", "5h30m60s", "5.5h30m", "5h34m32", "5h32s", "34m32s",
    "5h34:32", "5hm", "h",
  ]);
  refuses(false, [
    ...both, "91:00",
    "5h", "5h23m28s", "5°23m28s", "91°", "90°00′01″", "-5°60′", "5.5°30′",
    "5°23′28", "5°28″", "23′28″", "5° -23′", "- 5°", "5″", "°",
    // A curly mark in the wrong place, and the opening quotes ‘ and “.
    "5°28”", "23’28”", "5”", "5°23’28’", "5°60’", "5°23‘", "5°23’28“",
  ]);
});

const FIELDS = { target: "M 42", seconds: "30", count: "2", gain: "139", offset: "21" };

function start(fields) {
  const page = load();
  page.say();
  const inputs = page.run("blocks[0].inputs");
  for (const [name, value] of Object.entries({ ...FIELDS, ...fields })) {
    inputs[name].value = value;
  }
  page.el("start").click();
  return page;
}

test("a typed position is sent to the core as numbers", () => {
  const page = start({ ra: "5h 34m 32s", dec: "-5° 23′ 28.5″" });
  const { position } = JSON.parse(page.requests[0].body).plan.blocks[0];
  assert.ok(Math.abs(position.ra_hours - RA) < 1e-9);
  assert.ok(Math.abs(position.dec_degrees - DEC) < 1e-9);
});

test("a position that cannot be read starts nothing", () => {
  for (const fields of [{ ra: "5°", dec: "1" }, { ra: "5h", dec: "1h" }, { ra: "5h", dec: "" }]) {
    const page = start(fields);
    assert.equal(page.requests.length, 0);
    assert.match(page.el("plan-said").textContent, /^Block 1, (RA|Dec): /);
  }
});

// ---- A dark or bias block that matches no light ----

const WARNING = "block 2 (dark) has gain 21 and offset 80";
const HELD = { status: "needs_confirmation", reason: WARNING };

// A start that the core held back with its warning.
async function held() {
  const page = start({});
  page.requests[0].answer(409, HELD);
  await page.settle();
  return page;
}

test("a held start shows the warning, and its confirmation sends the same plan", async () => {
  const page = await held();
  assert.equal(page.el("mismatch").hidden, false);
  assert.equal(page.el("mismatch-text").textContent, WARNING);
  // Not at once, so that a double tap does not confirm it unread.
  assert.equal(page.el("start-anyway").disabled, true);
  page.advance(1000);
  page.el("start-anyway").click();
  const [first, again] = page.requests.map((request) => JSON.parse(request.body));
  assert.equal(first.confirm_calibration_mismatch, undefined);
  assert.equal(again.confirm_calibration_mismatch, true);
  assert.equal(again.type, "start");
  assert.deepEqual(again.plan, first.plan);
  assert.notEqual(again.command_id, first.command_id);
  assert.equal(page.el("mismatch").hidden, true);
});

test("the confirmation is not offered without a warning", async () => {
  const page = start({});
  assert.equal(page.el("mismatch").hidden, true);
  page.requests[0].answer(409, { status: "refused", reason: "no camera is configured" });
  await page.settle();
  assert.equal(page.el("mismatch").hidden, true);
});

test("an edit of the plan, a Stop or a new run withdraws the offer", async () => {
  const withdrawals = [
    (page) => page.el("plan").listeners.input(),
    (page) => page.el("plan").listeners.change(),
    (page) => page.el("add-block").click(),
    (page) => page.run("blocks[0].box.children.at(-1)").click(),
    (page) => page.el("stop").click(),
    (page) => page.say({ run_id: "another" }),
  ];
  for (const withdraw of withdrawals) {
    const page = await held();
    withdraw(page);
    assert.equal(page.el("mismatch").hidden, true, String(withdraw));
  }
});

test("a warning for a plan that was edited or stopped meanwhile offers nothing", async () => {
  for (const meanwhile of [
    (page) => page.el("plan").listeners.input(),
    (page) => page.el("stop").click(),
  ]) {
    const page = start({});
    meanwhile(page);
    page.requests[0].answer(409, HELD);
    await page.settle();
    assert.equal(page.el("mismatch").hidden, true, String(meanwhile));
  }
});

// ---- Stop and its result ----

// The core's result of the latest Stop, as the state holds it.
const stopped = (press, text = "Stop: the mount answered that it stopped") => ({
  press,
  mount: { state: "done", text },
  guider: { state: "done", text: "Stop: PHD2 answered that it stopped" },
});
const UNSURE = "NOT known to be the result of your last press of Stop; it may be an earlier press's:";
const result = (page) => page.el("stop-result").children.map((child) => child.textContent);
const RESULT = ["Stop: the mount answered that it stopped", "Stop: PHD2 answered that it stopped"];
const ACCEPTED = (press, run = "run") => ({ status: "accepted", run_id: run, press });

// Presses Stop and has the core answer it.
async function press(page, number) {
  page.el("stop").click();
  page.requests.at(-1).answer(200, ACCEPTED(number));
  await page.settle();
}

test("a result is shown plainly before this page has pressed Stop", () => {
  const page = load();
  page.say({ stop: stopped(3) });
  assert.equal(page.el("stop-result").hidden, false);
  assert.deepEqual(result(page), RESULT);
});

test("Stop sends what it did: a POST with no body", () => {
  const page = load();
  page.say();
  page.el("stop").click();
  const { path, body, method } = page.requests[0];
  assert.deepEqual([path, method, body], ["/api/stop", "POST", undefined]);
});

test("an earlier press's result is marked under a Stop with no answer", async () => {
  const page = load();
  page.say();
  await press(page, 1);
  page.say({ stop: stopped(1) });
  assert.deepEqual(result(page), RESULT);
  // From the press on, before anything more is heard.
  page.el("stop").click();
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  page.advance(5000);
  assert.match(page.el("stop-said").textContent, /^Stop has NOT been answered/);
  page.say({ stop: stopped(1), instrume: "camera" });
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  page.requests.at(-1).fail();
  await page.settle();
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
});

test("a result stays marked under a Stop that was refused", async () => {
  const page = load();
  page.say({ stop: stopped(1) });
  page.el("stop").click();
  page.requests[0].answer(503);
  await page.settle();
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
});

test("the result of the new press is shown plainly once the state brings it", async () => {
  const page = load();
  page.say({ stop: stopped(1) });
  await press(page, 2);
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  page.say({ stop: stopped(2) });
  assert.deepEqual(result(page), RESULT);
});

test("the state may bring the new result before Stop is answered", async () => {
  const page = load();
  page.say({ stop: stopped(1) });
  page.el("stop").click();
  page.say({ stop: stopped(2) });
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  page.requests[0].answer(200, ACCEPTED(2));
  await page.settle();
  assert.deepEqual(result(page), RESULT);
});

test("a later press's result, from another page, is not marked", async () => {
  const page = load();
  page.say();
  await press(page, 2);
  page.say({ stop: stopped(3) });
  assert.deepEqual(result(page), RESULT);
});

test("press numbers of another run of the core are not compared", async () => {
  const page = load();
  page.say({ stop: stopped(5) });
  page.el("stop").click();
  page.requests[0].answer(200, ACCEPTED(1, "next-run"));
  await page.settle();
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  page.say({ run_id: "next-run", stop: stopped(1) });
  assert.deepEqual(result(page), RESULT);
});

test("an earlier result is marked under a new Stop while the view is stale", () => {
  const page = load();
  page.say({ stop: stopped(1) });
  page.advance(16000);
  page.el("stop").click();
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
});

test("an earlier press's answer, or lack of one, does not speak for the new press", async () => {
  const page = load();
  page.say({ stop: stopped(1) });
  page.el("stop").click();
  page.advance(4000);
  page.el("stop").click();
  // The first press's 5 s pass.
  page.advance(1000);
  assert.equal(page.el("stop-said").textContent, "Sending Stop…");
  page.requests[0].answer(200, ACCEPTED(1));
  await page.settle();
  assert.equal(page.el("stop-said").textContent, "Sending Stop…");
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  page.advance(4000);
  assert.match(page.el("stop-said").textContent, /^Stop has NOT been answered/);
});

// ---- Stop and a reload (issue #418) ----

// The result as a page loaded again in the same tab first shows it.
function reloaded(tab, stop, run) {
  const page = load(tab);
  page.say({ stop, ...(run && { run_id: run }) });
  return result(page);
}

test("a reload keeps the mark on the result of a Stop with no answer", async () => {
  const tab = tabStorage();
  const page = load(tab);
  page.say({ stop: stopped(1) });
  page.el("stop").click();
  // While the answer is still waited for, and after it has failed.
  assert.deepEqual(reloaded(tab, stopped(1)), [UNSURE, ...RESULT]);
  page.requests[0].fail();
  await page.settle();
  assert.deepEqual(reloaded(tab, stopped(1)), [UNSURE, ...RESULT]);
  // The core may have got it, but the page cannot know which press it was.
  assert.deepEqual(reloaded(tab, stopped(2)), [UNSURE, ...RESULT]);
});

test("a reload keeps the mark on the result under a refused Stop", async () => {
  const tab = tabStorage();
  const page = load(tab);
  page.say({ stop: stopped(1) });
  page.el("stop").click();
  page.requests[0].answer(503);
  await page.settle();
  assert.deepEqual(reloaded(tab, stopped(1)), [UNSURE, ...RESULT]);
});

test("a reload keeps the number of an answered press", async () => {
  const tab = tabStorage();
  const page = load(tab);
  page.say();
  await press(page, 2);
  // A state that is behind the answer.
  assert.deepEqual(reloaded(tab, stopped(1)), [UNSURE, ...RESULT]);
  assert.deepEqual(reloaded(tab, stopped(2)), RESULT);
  assert.deepEqual(reloaded(tab, stopped(3)), RESULT);
  assert.deepEqual(reloaded(tab, stopped(2), "next-run"), [UNSURE, ...RESULT]);
});

test("an answered press after a reload shows its result plainly", async () => {
  const tab = tabStorage();
  load(tab).el("stop").click();
  const page = load(tab);
  page.say({ stop: stopped(1) });
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
  await press(page, 2);
  page.say({ stop: stopped(2) });
  assert.deepEqual(result(page), RESULT);
  assert.deepEqual(reloaded(tab, stopped(2)), RESULT);
});

test("another tab, which has not pressed Stop, shows the result unmarked", () => {
  const page = load();
  page.say({ stop: stopped(1) });
  page.el("stop").click();
  assert.deepEqual(reloaded(tabStorage(), stopped(1)), RESULT);
});

test("Stop is sent, and the result marked, where the browser stores nothing", () => {
  const refuse = () => { throw new Error("storage is off"); };
  const page = load({ getItem: refuse, setItem: refuse });
  page.say({ stop: stopped(1) });
  assert.deepEqual(result(page), RESULT);
  page.el("stop").click();
  assert.equal(page.requests[0].path, "/api/stop");
  assert.deepEqual(result(page), [UNSURE, ...RESULT]);
});

// ---- Going on after what reconcile found (issue #410) ----

const sent = (page) => JSON.parse(page.requests.at(-1).body);

test("with nothing left to decide, Resume is shown and opens the session again", () => {
  for (const status of ["ready_to_resume", "needs_resolution"]) {
    const page = load();
    page.say({ status, session: "s1", sessions: ["s1"] });
    assert.equal(page.el("resume").hidden, false, status);
    assert.equal(page.el("skip-lights").hidden, true, status);
    assert.equal(page.el("sessions").value, "s1", status);
    page.el("resume").click();
    assert.equal(sent(page).type, "resume");
    assert.equal(sent(page).session, "s1");
  }
});

test("Resume is not shown beside a question of an unresolved session", () => {
  const page = load();
  for (const status of ["ready_to_resume", "needs_resolution"]) {
    page.say({ status, session: "s1", sessions: ["s1"], prompt: FLIP });
    assert.equal(page.el("resume").hidden, true, status);
  }
});

test("a list that can no longer be read offers no session from before", () => {
  const page = load();
  const offered = () => page.el("sessions").children.map((option) => option.value);
  page.say({ sessions: ["s1"] });
  assert.deepEqual(offered(), ["", "s1"]);
  page.say({ sessions: null });
  assert.deepEqual(offered(), [""]);
  assert.match(page.el("sessions-said").textContent, /could not be listed/);
});

test("a paused sequence is resumed without naming a session", () => {
  const page = load();
  page.say({ status: "paused", session: "s1" });
  page.el("resume").click();
  assert.equal(sent(page).session, undefined);
});

// ---- Confirming the mount with no session ----

test("the mount is not offered to confirm while its driver is not connected", () => {
  const page = load();
  const hidden = (connection, more) => {
    page.say({
      mount: { note: "", cutoff_running: false, readings: connection && { connection } },
      ...more,
    });
    return page.el("hold-mount").hidden;
  };
  const connected = { state: "settled", property: "ok", value: "connected" };
  const disconnected = { state: "settled", property: "idle", value: "disconnected" };
  assert.equal(hidden(connected), false);
  assert.equal(hidden(disconnected), true);
  // The core refuses the command on an alert too, whatever was last reported.
  assert.equal(hidden({ state: "alert", last: "connected" }), true);
  assert.equal(hidden(connected), false);
  // Where the core leaves the connection to the claim, so does the page.
  assert.equal(hidden({ state: "unknown", why: "connection_lost" }), false);
  assert.equal(hidden({ state: "busy", last: "disconnected" }), false);
  assert.equal(hidden(null), false);
  // A connected driver does not offer it in a session.
  assert.equal(hidden(connected, { status: "paused", session: "s1" }), true);
});

test("while the button is hidden for the driver's connection, the page says what is needed", () => {
  assert.match(ui("index.html"),
    /id="hold-mount-why"[^>]*>The mount cannot be confirmed while its driver is not connected: connect it where it is controlled, or open a session\.</);
  const page = load();
  const said = (connection, more) => {
    page.say({
      mount: { note: "", cutoff_running: false, readings: connection && { connection } },
      ...more,
    });
    return !page.el("hold-mount-why").hidden;
  };
  const connected = { state: "settled", property: "ok", value: "connected" };
  const disconnected = { state: "settled", property: "idle", value: "disconnected" };
  assert.equal(said(connected), false);
  assert.equal(said(disconnected), true);
  assert.equal(said(connected), false);
  assert.equal(said({ state: "alert", last: "connected" }), true);
  // Where the button stays, nothing is said.
  assert.equal(said({ state: "unknown", why: "connection_lost" }), false);
  assert.equal(said({ state: "busy", last: "disconnected" }), false);
  assert.equal(said(null), false);
  // Nor where it would not be offered with a connected driver either.
  assert.equal(said(disconnected, { status: "finished" }), true);
  assert.equal(said(disconnected, { status: "paused", session: "s1" }), false);
  assert.equal(said(disconnected, { status: "needs_resolution", session: "s1" }), false);
  assert.equal(said(disconnected, { mount: { note: "", readings: { connection: disconnected } } }), false);
});

// ---- The recorded answers (issue #417) ----

const recorded = (at, prompt) =>
  ({ at, prompt, choice: null, readings: `camera: cooler off at ${at}` });
const answers = (page) => page.el("answers").children;
const rows = (page) => answers(page)[0].children[0].children.slice(1)
  .map((row) => row.children.map((cell) => cell.textContent));

test("every recorded answer is listed, the newest first", () => {
  const page = load();
  const first = recorded("2026-01-01T00:00:00.000Z", "mount_state");
  const second = { ...recorded("2026-01-01T00:05:00.000Z", "target"), choice: "expected pier side east" };
  page.say({ session: "s", answers: [first, second] });
  assert.deepEqual(rows(page), [
    [second.at, "target", second.choice, second.readings],
    [first.at, "mount state", "", first.readings],
  ]);
  const third = recorded("2026-01-01T00:09:00.000Z", "flip");
  page.say({ session: "s", answers: [first, second, third] });
  assert.equal(rows(page).length, 3);
  assert.equal(rows(page)[0][1], "flip");
});

test("an empty list says whether there is a session to hold answers", () => {
  const page = load();
  page.say();
  assert.deepEqual(answers(page).map((one) => one.textContent), ["No session is open."]);
  page.say({ session: "s" });
  assert.deepEqual(answers(page).map((one) => one.textContent),
    ["No answer is recorded in this session's journal."]);
});
