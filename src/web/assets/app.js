"use strict";

const $ = (id) => document.getElementById(id);

// More than two missed heartbeats (15 s apart) means the stream is dead.
const HEARTBEAT_SILENCE_MS = 35000;

let state = null;
let live = false;
let events = null;
let eventsOpen = false;
let lastMessageAt = 0;
let watchdog = null;
let backoff = 0;
let reconnectTimer = null;
let page = "home";
let videoShot = null;
let videoAngle = 1;
let videoRequest = 0;
let videoRetryOffered = false;
let videoFrameRequest = 0;
// The tab a deep link (the fragment's view) opens once the page is up.
let remoteViewHint = null;

function element(tag, className, text) {
  const node = document.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

function clear(node) {
  while (node.firstChild) node.removeChild(node.firstChild);
}

function setMessage(node, text) {
  node.textContent = text || "";
  node.hidden = !text;
}

let toastTimer = null;
function toast(text) {
  const node = $("toast");
  node.textContent = text;
  node.hidden = false;
  if (toastTimer) clearTimeout(toastTimer);
  toastTimer = setTimeout(() => { node.hidden = true; }, 4000);
}

// The two palette shapes the read model carries: the computer's own
// (`theme`, long keys) and the device-look table's (`appearance`, tiny
// keys — it holds 126 palettes). Both are applied through the same CSS
// variables; every colour comes from Rust, the page only maps the keys.
const LONG_PALETTE_KEYS = {
  accent: "--accent", onAccent: "--on-accent", surface: "--surface", panel: "--panel",
  card: "--card", stripe: "--stripe", button: "--button", hover: "--hover",
  border: "--border", text: "--text", strong: "--strong", muted: "--muted",
  ok: "--ok", warn: "--warn", danger: "--danger", idle: "--idle",
  on_idle: "--on-idle", on_danger: "--on-danger",
};
// Category squares: fill and glyph ink, computed in Rust (theme.rs).
const CATEGORY_NAMES = ["device", "monitor", "sim", "putt", "replay", "lastshot", "home", "storage", "app", "adv"];
CATEGORY_NAMES.forEach((name) => {
  LONG_PALETTE_KEYS["cat_" + name] = "--cat-" + name;
  LONG_PALETTE_KEYS["cat_" + name + "_ink"] = "--cat-" + name + "-ink";
});
const SHORT_PALETTE_KEYS = {
  ac: "--accent", oa: "--on-accent", su: "--surface", pa: "--panel",
  ca: "--card", st: "--stripe", bu: "--button", ho: "--hover",
  bo: "--border", te: "--text", sg: "--strong", mu: "--muted",
  ok: "--ok", wn: "--warn", dg: "--danger",
  idl: "--idle", okt: "--ok-text", wnt: "--warn-text", dgt: "--danger-text",
};

function applyPalette(palette, short, dark) {
  const keys = short ? SHORT_PALETTE_KEYS : LONG_PALETTE_KEYS;
  for (const [key, cssName] of Object.entries(keys)) {
    if (palette[key]) document.documentElement.style.setProperty(cssName, palette[key]);
  }
  if (short && palette.tl && palette.ik) {
    // Compact table form: `tl` = ten rrggbb fills, `ik` = a w/b ink letter
    // for each of ten squares, then on-idle and on-danger.
    const root = document.documentElement.style;
    const ink = (i) => (palette.ik[i] === "w" ? "#ffffff" : "#000000");
    CATEGORY_NAMES.forEach((name, i) => {
      root.setProperty("--cat-" + name, "#" + palette.tl.slice(i * 6, i * 6 + 6));
      root.setProperty("--cat-" + name + "-ink", ink(i));
    });
    root.setProperty("--on-idle", ink(10));
    root.setProperty("--on-danger", ink(11));
  }
  document.documentElement.style.colorScheme = dark ? "dark" : "light";
  applyGlassTokens(palette, short);
  // Light mode is a CSS switch too: the category squares pick their
  // light-mode variants from it.
  document.documentElement.dataset.dark = dark ? "1" : "0";
  const surface = short ? palette.su : palette.surface;
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta && surface) meta.content = surface;
}

// Apple Liquid Glass tokens, derived from the palette being painted: the
// frosted surface (card and the stronger bar tint) and the specular edge
// are mixes of the palette's own colours, never typed colours. The page's
// CSS holds the same formulas, so a browser without this script is right.
function applyGlassTokens(palette, short) {
  const card = short ? palette.ca : palette.card;
  const panel = short ? palette.pa : palette.panel;
  const strong = short ? palette.sg : palette.strong;
  const root = document.documentElement.style;
  if (card) root.setProperty("--glass-bg", `color-mix(in srgb, ${card} 62%, transparent)`);
  if (panel) root.setProperty("--glass-bg-strong", `color-mix(in srgb, ${panel} 78%, transparent)`);
  if (strong) root.setProperty("--glass-edge", `color-mix(in srgb, ${strong} 28%, transparent)`);
}

function setTheme(theme) {
  applyPalette(theme, false, theme.dark);
}

// ── One function decides every button's enabled state (items 7 and 15) ────

function setButton(id, disabled, hidden) {
  const el = $(id);
  if (hidden !== undefined) el.hidden = hidden;
  el.disabled = disabled;
}

function applyEnabled() {
  if (!state) return;
  const on = live;
  const sim = state.simulator;
  const choosing = sim.phase === "choosing";
  const searching = sim.phase === "looking" || sim.phase === "connecting";
  // Fixed slots like the desktop card: Connect is hidden while choosing,
  // Cancel appears only while searching or choosing, Disconnect only when
  // connected.
  setButton("sim-connect", !on || sim.phase !== "idle", choosing);
  setButton("sim-cancel", !on || !(searching || choosing), !searching && !choosing);
  setButton("sim-disconnect", !on || sim.phase !== "connected", sim.phase !== "connected");
  const mon = state.monitor;
  // The desktop keeps all four monitor buttons live in every link state:
  // Connect while connecting, Disconnect while nothing is connected.
  setButton("monitor-connect", !on);
  setButton("monitor-disconnect", !on);
  setButton("monitor-arm", !on || !mon.connected || mon.armed);
  setButton("monitor-disarm", !on || !mon.connected || !mon.armed);
  // The Home card's actions.
  // Enable Webcam Putting (the master switch) off: no Connect/Disconnect and
  // Auto Close greyed out; the switch itself is a row in the settings.
  const puttingMaster = !!(state.putting && state.putting.master);
  setButton("putting-connect", !on || !puttingMaster, !puttingMaster);
  setButton("putting-disconnect", !on || !puttingMaster, !puttingMaster);
  setButton("putting-autoclose", !on || !puttingMaster);
  setButton("sim-start", !on);
  // The test shot is hidden altogether while it is not allowed — Tournament
  // Mode on or locked, or a Pureplay simulator connected — rather than the
  // desktop's greyed button and reason line: no greyed button, no note, no
  // empty gap in the button row (the card keeps its other buttons). The
  // server still refuses the action with the desktop's own words if a stale
  // page sends it, and the button comes back as soon as it is allowed.
  const testShown = on && state.test_shot_allowed;
  setButton("sim-test", !testShown, !testShown);
  const armed = $("monitor-armed");
  armed.textContent = mon.armed ? "ARMED" : "NOT ARMED";
  armed.className = `pill ${mon.armed ? "armed" : ""}`;
  // Video buttons follow the live flag and the current shot state.
  for (const button of document.querySelectorAll(".video-btn")) {
    const shot = shotById(button.dataset.shot);
    const video = shot && shot.videos.find((v) => String(v.angle) === button.dataset.angle);
    button.disabled = !on || !video || video.status !== "ready";
  }
}

// The same colour rules as the desktop status banners, including the
// desktop's blue-grey for a connection in progress.
// The colour comes from the server's tone key — the one table the desktop
// banners paint from — never from re-reading the words on the banner.
function toneClass(tone) {
  if (tone === "good") return "ok";
  if (tone === "warning") return "warn";
  return "idle";
}

function setLive(next, detail) {
  live = next;
  $("lost").hidden = next;
  if (!next && detail) $("lost-detail").textContent = detail;
  if (!next) {
    pauseVideo();
    // A dead stream or an ended session closes an open card popup too: the
    // card goes back to the page, whatever level is in force.
    if (cardPopupSection) requestCloseCardPopup();
  }
  hideBoot();
  applyEnabled();
}

// The static boot line: visible without any JavaScript until the page's own
// UI is up. The error handlers that fill it in live in boot-error.js, which
// loads before this file so a failure here still leaves a message.
function hideBoot() {
  const boot = $("boot");
  if (boot) boot.hidden = true;
}

// A firewall drop leaves a request hanging forever; the page gives up after
// a short while and says so instead of staying blank.
async function fetchWithTimeout(url, options, ms) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), ms);
  try {
    return await fetch(url, { ...options, signal: controller.signal });
  } finally {
    clearTimeout(timer);
  }
}

function unreachableMessage() {
  const port = location.port || "80";
  return "The app can't be reached. Check that the page is on in the app and "
    + `that the computer's firewall allows port ${port}.`;
}

function showPair(message) {
  closeEvents();
  setLive(false, message || "Pair this device first.");
  // A 401 is not a lost connection: the server answered. The lost banner
  // belongs to unreachable servers and the retry button.
  $("lost").hidden = true;
  $("app").hidden = true;
  $("pair").hidden = false;
  closeVideo();
  setMessage($("pair-message"), message || "");
}

function showApp() {
  $("pair").hidden = true;
  $("app").hidden = false;
  hideBoot();
  // A deep link (the fragment's view, like the handoff's) opens its tab once
  // the page is on screen.
  if (remoteViewHint) {
    const hint = remoteViewHint;
    remoteViewHint = null;
    showPage(hint);
  }
  // The first renders happened while the app was hidden: sizes measured
  // zero then, so equalise and fit now that the page is on screen.
  reEqualVideos();
  fitRecentList();
  fitMetricTiles();
}

function showPage(name) {
  page = name;
  for (const tab of ["home", "shots", "remote", "settings"]) {
    $(`tab-${tab}`).classList.toggle("selected", tab === name);
    $(`tab-${tab}`).setAttribute("aria-selected", tab === name ? "true" : "false");
    $(`page-${tab}`).hidden = tab !== name;
  }
  // The tiles measure zero while their page is hidden: a shot that arrived
  // on another tab fitted nothing, so the tiles fit once the page is back.
  if (name === "home") fitMetricTiles();
  if (name === "remote") renderRemote();

  // The settings model loads when the page opens, not with every shot.
  if (name === "settings") {
    fetchSettings();
    if (settingsModel) renderSettingsTab();
    // The wide shell opens with a page selected, like the mockup: the
    // right pane is never blank on open. Back still returns to the list.
    if (settingsView === null && window.innerWidth >= 700) {
      openSettingsPage("monitor", true);
    }
  }
}

// The split view is a width decision: follow the window like the mockup.
window.addEventListener("resize", () => {
  if (page === "settings") applySettingsPanes();
});

// ── HTTPS handoff ──────────────────────────────────────────────────────────

// A plain-HTTP session can continue over HTTPS: the page asks the computer
// for a one-time code and opens the same host on the secure scheme with it,
// still signed in on this same device. The offer only appears when the
// computer says the secure half is actually answering (state.https_available:
// the connection choice is not HTTP-only and a certificate is in place).
// The code is high-entropy, single use, lives at most a minute, and is bound
// to this device and this address; it travels in the fragment, never in a
// query string, and never reaches the log.
function httpsHandoffAvailable() {
  return location.protocol === "http:" && !!state && state.https_available === true;
}

// The button that starts the handoff, with the one-time certificate note
// next to it when asked for: a self-signed certificate makes the phone warn
// once before it trusts the computer, and the note says so where the tap is.
function handoffRow(label, withNote) {
  const wrap = element("div", "https-handoff");
  const button = element("button", "button", label);
  button.type = "button";
  button.addEventListener("click", () => openOverHttps(button));
  wrap.appendChild(button);
  if (withNote) {
    wrap.appendChild(element("div", "setting-note",
      "Your phone may ask once about the computer's self-signed certificate: choose to continue."));
  }
  return wrap;
}

async function openOverHttps(button) {
  if (button.disabled) return;
  button.disabled = true;
  let body = {};
  try {
    const response = await fetchWithTimeout("/api/handoff", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({}),
    }, 8000);
    body = await response.json().catch(() => ({}));
    if (response.ok && body.code) {
      // The code rides in the fragment: the same host and port, the secure
      // scheme, and the view the user was on, so the secure page opens where
      // the plain page stood.
      location.href = `https://${location.host}/#handoff-${body.code}-${page}`;
      return;
    }
    toast(body.error || "The secure sign-in could not start.");
  } catch {
    toast("The computer could not be reached for the secure sign-in.");
  } finally {
    button.disabled = false;
  }
}

// The secure page's half: spend the fragment's code for a Secure session on
// the same device record, then land on the view the link carried. An expired
// or spent code lands on the normal pairing screen with a plain message.
async function exchangeHandoff(code, view) {
  let response;
  try {
    response = await fetchWithTimeout("/api/handoff", {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ code }),
    }, 8000);
  } catch {
    showPair(unreachableMessage());
    return;
  }
  if (response.ok) {
    const result = await fetchState();
    if (result === "ok") {
      openEvents();
      showPage(view);
      return;
    }
  }
  const body = await response.json().catch(() => ({}));
  showPair(body.error || "That link has expired or was already used. Pair this device again.");
}

// ── Server connection (item 6) ─────────────────────────────────────────────

// The script this page is running. A computer restart may serve a different
// one: the reconnect below would otherwise keep the old behaviour forever (a
// page left open across a restart reconnects but never re-runs its own file).
// One fresh load per change, never a loop: the sessionStorage mark stops a
// second reload for the very script this page already took on.
const RUNNING_SCRIPT = fetch("/app.js", { credentials: "same-origin" })
  .then((response) => (response.ok ? response.text() : null))
  .catch(() => null);

async function reloadOnceForNewScript() {
  const running = await RUNNING_SCRIPT;
  const fresh = await fetch("/app.js", { credentials: "same-origin" })
    .then((response) => (response.ok ? response.text() : null))
    .catch(() => null);
  if (!running || !fresh || running === fresh) return;
  const key = "mlm2pro-script-reload";
  let seen = null;
  try {
    seen = sessionStorage.getItem(key);
  } catch {
    seen = null;
  }
  if (seen === fresh) return;
  try {
    sessionStorage.setItem(key, fresh);
  } catch {
    // A full store must not block the reload.
  }
  location.reload();
}

async function fetchState() {
  const response = await fetchWithTimeout(
    "/api/state",
    { credentials: "same-origin" },
    8000,
  );
  if (response.status === 401) {
    // The plain before-pairing state: no message. A message belongs to a
    // refusal that really happened (an action's 401 keeps its own).
    showPair("");
    return "pair";
  }
  if (!response.ok) throw new Error("state");
  state = await response.json();
  showApp();
  setLive(true);
  render();
  // Boot and every reconnect pass through here: this is where a page left
  // open across a restart learns its script is stale.
  reloadOnceForNewScript();
  return "ok";
}

function closeEvents() {
  if (events) { events.close(); events = null; }
  eventsOpen = false;
  if (watchdog) { clearInterval(watchdog); watchdog = null; }
}

function scheduleReconnect() {
  if (reconnectTimer) return;
  // While a phone-triggered update runs, the computer goes away and comes
  // back: probe again every two seconds (K5) instead of backing off to the
  // quiet-page ceiling.
  const ceiling = updatePending() ? 2000 : 15000;
  const delay = backoff === 0 ? 500 : Math.min(backoff * 2, ceiling);
  backoff = delay;
  reconnectTimer = setTimeout(() => {
    reconnectTimer = null;
    openEvents();
  }, delay);
}

function openEvents() {
  closeEvents();
  const source = new EventSource("/events", { withCredentials: true });
  events = source;
  // The watchdog must cover a stream that opens and stays silent, so the
  // silence clock starts here, not with the first snapshot.
  eventsOpen = true;
  lastMessageAt = Date.now();
  startWatchdog();
  source.addEventListener("snapshot", (event) => {
    state = JSON.parse(event.data);
    lastMessageAt = Date.now();
    backoff = 0;
    eventsOpen = true;
    showApp();
    setLive(true);
    render();
    startWatchdog();
    if (settingsModel || page === "settings") fetchSettings();
  });
  source.addEventListener("patch", (event) => {
    if (!state) return;
    const patch = JSON.parse(event.data);
    for (const [key, value] of Object.entries(patch)) state[key] = value;
    lastMessageAt = Date.now();
    backoff = 0;
    setLive(true);
    render();
    // The settings model reloads when the computer's settings move — a shot
    // arriving does not move them.
    if (patch.settings_rev !== undefined && (settingsModel || page === "settings")) {
      fetchSettings();
    }
  });
  // The server's heartbeat is a visible event: a quiet page (no state
  // changes for minutes) stays live instead of reconnecting on the
  // watchdog's silence clock.
  source.addEventListener("ping", () => {
    lastMessageAt = Date.now();
  });
  source.onerror = () => {
    eventsOpen = false;
    closeEvents();
    probeThenRetry();
  };
}

let probing = false;
async function probeThenRetry() {
  // visibilitychange, pageshow and online can fire together: one probe at a
  // time, and a pending reconnect timer never doubles up with a live probe.
  if (probing) return;
  probing = true;
  try {
    const result = await fetchState();
    if (result === "ok") {
      if (reconnectTimer) {
        clearTimeout(reconnectTimer);
        reconnectTimer = null;
      }
      openEvents();
    }
    return; // pair form already shown
  } catch {
    setLive(false, "Reconnecting…");
    scheduleReconnect();
  } finally {
    probing = false;
  }
}

function startWatchdog() {
  if (watchdog) clearInterval(watchdog);
  watchdog = setInterval(() => {
    if (!eventsOpen) return;
    if (Date.now() - lastMessageAt > HEARTBEAT_SILENCE_MS) {
      closeEvents();
      setLive(false, "Reconnecting…");
      scheduleReconnect();
    }
  }, 5000);
}

// The type this page knows about itself. An iPad calls itself a Mac, so touch
// points settle that case; the server stores only these four words.
function deviceKind() {
  const ua = navigator.userAgent;
  const touch = navigator.maxTouchPoints || 0;
  if (/iPad/i.test(ua) || (/Macintosh/i.test(ua) && touch > 1)) return "ipad";
  if (/iPhone|iPod/i.test(ua)) return "iphone";
  if (/Android/i.test(ua)) return "android";
  return "computer";
}

async function pair() {
  const button = $("pair-button");
  button.disabled = true;
  setMessage($("pair-message"), "");
  try {
    const response = await fetchWithTimeout(
      "/api/pair",
      {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ code: $("pair-code").value.trim(), device: deviceKind() }),
      },
      8000,
    );
    if (response.ok) {
      $("pair-code").value = "";
      backoff = 0;
      showApp();
      await fetchState();
      openEvents();
      return;
    }
    if (response.status === 429) {
      const seconds = Number(response.headers.get("retry-after") || 0);
      setMessage($("pair-message"), `Too many wrong codes. Try again in ${Math.max(1, seconds)} s.`);
    } else {
      const body = await response.json().catch(() => ({}));
      setMessage($("pair-message"), body.error || "This code is wrong or has expired.");
    }
  } catch {
    setMessage($("pair-message"), unreachableMessage());
  } finally {
    button.disabled = false;
  }
}

function action(payload, quiet = false, keepalive = false) {
  if (!live) return Promise.resolve({ ok: false, error: "Not connected." });
  return fetch("/api/action", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
    // keepalive lets a release fetch finish as the page goes away, so a held
    // key is not left down by an aborted request.
    keepalive,
  })
    .then(async (response) => {
      if (response.status === 401) { showPair("Pair this device again."); return { ok: false, error: "Pair this device again." }; }
      const body = await response.json().catch(() => ({}));
      if (!response.ok) {
        if (!quiet) toast(body.error || "That change was refused.");
        // A refused change must not leave the control on the refused value.
        refreshSettingsUI(false);
        return { ok: false, error: body.error || "That change was refused." };
      }
      // Any write can move the settings (the Home card's Auto Close is one);
      // the model reloads while the Settings page is open.
      if (page === "settings") fetchSettings();
      return { ok: true };
    })
    .catch(() => {
      setLive(false, "Reconnecting…");
      refreshSettingsUI();
      scheduleReconnect();
      return { ok: false, error: "The computer is unreachable." };
    });
}

// ── Rendering (item 7: in-place updates, nodes survive patches) ────────────

function fmt(value, digits) {
  if (!Number.isFinite(value)) return "—";
  return value.toFixed(digits);
}

const METRIC_FIELDS = [
  ["Ball Speed", "ball_speed", 1, "mph", "BallSpeed"],
  ["Club Speed", "club_speed", 1, "mph", "ClubSpeed"],
  ["Smash", "smash", 2, "", "Smash"],
  ["Carry (LM)", "carry", 0, "yd", "Carry"],
  ["Total (LM)", "total", 0, "yd", "Total"],
  ["Side Carry (LM)", "side_carry", 0, "yd", "SideCarry"],
  ["Apex (LM)", "apex", 0, "yd", "Apex"],
  ["Spin Rate", "spin_rate", 0, "rpm", "SpinRate"],
  ["Spin Axis", "spin_axis", 1, "°", "SpinAxis"],
  ["Launch H", "launch_horizontal", 1, "°", "LaunchH"],
  ["Launch V", "launch_vertical", 1, "°", "LaunchV"],
  ["Back Spin", "back_spin", 0, "rpm", "BackSpin"],
  ["Side Spin", "side_spin", 0, "rpm", "SideSpin"],
  ["Descent", "descent_angle", 1, "°", "Descent"],
  ["Attack", "attack_angle", 1, "°", "Attack"],
  ["Club Path", "club_path", 1, "°", "ClubPath"],
  ["Face", "face_angle", 1, "°", "FaceAngle"],
  ["Loft", "dynamic_loft", 1, "°", "DynamicLoft"],
  ["Impact H", "impact_horizontal", 2, "in", "ImpactH"],
  ["Impact V", "impact_vertical", 2, "in", "ImpactV"],
];

// The launch monitor's own values arrive as null when the unit did not
// measure them, so a 0 in one of these is a measurement (dead centre, a 0°
// attack) and shows. The plain fields keep the old rule: a 0 where the unit
// only measures above zero means "not measured", except the spin axis, whose
// 0 is straight.
const NULL_MEANS_ABSENT = new Set([
  "smash", "attack_angle", "club_path", "carry", "total", "side_carry",
  "apex", "descent_angle", "face_angle", "dynamic_loft",
  "impact_horizontal", "impact_vertical",
]);

function metricUnmeasured(key, raw) {
  return NULL_MEANS_ABSENT.has(key)
    ? !Number.isFinite(raw)
    : !Number.isFinite(raw) || (raw === 0 && key !== "spin_axis");
}

function metricText(key, raw, digits) {
  if (key === "spin_rate" || key === "back_spin" || key === "side_spin") {
    return String(Math.round(raw));
  }
  return fmt(raw, digits);
}

let metricTiles = null;
let metricTilesSig = "";
function renderMetrics() {
  const host = $("last-metrics");
  const last = state.last_shot;
  // With no shot the card stays compact (CSS), instead of growing into the
  // room the page has left.
  const card = host.closest(".last-shot");
  if (card) card.classList.toggle("empty", !last);
  // Which values show, in which order and how big is this device's own
  // choice, stored beside its look; the computer's lists stay the
  // computer's. A value the unit did not measure gets no tile at all — the
  // grid closes up, like the desktop's Last Shot.
  const pick = deviceDisplay().lastShot;
  const sig = JSON.stringify(pick);
  if (!metricTiles || sig !== metricTilesSig) {
    metricTilesSig = sig;
    clear(host);
    metricTiles = pick.map((entry) => {
      const field =
        METRIC_FIELDS.find((f) => f[4] === entry.id) || METRIC_FIELDS[0];
      const tile = element("div", entry.big ? "metric big" : "metric");
      const value = element("div", "metric-value", "—");
      tile.appendChild(element("div", "metric-label", field[0]));
      tile.appendChild(value);
      host.appendChild(tile);
      return { tile, value, field };
    });
    if (!last) host.appendChild(element("p", "weak", "No shots yet. Connect and swing!"));
  }
  const empty = host.querySelector(".weak");
  if (!last) {
    if (!empty) host.appendChild(element("p", "weak", "No shots yet. Connect and swing!"));
    for (const t of metricTiles) t.tile.hidden = true;
    return;
  }
  if (empty) empty.remove();
  pick.forEach((entry, i) => {
    const [, key, digits, unit] = metricTiles[i].field;
    const raw = last.metrics[key];
    const cell = metricTiles[i].tile;
    const value = metricTiles[i].value;
    if (metricUnmeasured(key, raw)) {
      cell.hidden = true;
      // The tile is gone from the grid, but its node stays: never leave the
      // previous shot's number inside it.
      value.textContent = "—";
      return;
    }
    cell.hidden = false;
    let text;
    if (key === "club_speed") {
      text = fmt(raw, digits);
    } else {
      text = metricText(key, raw, digits);
    }
    value.textContent = "";
    value.appendChild(document.createTextNode(text));
    if (unit) {
      const span = element("span", "metric-unit", unit);
      if (unit === "°") span.classList.add("deg");
      value.appendChild(span);
    }
  });
  fitMetricTiles();
}

// ── Fitting the Last Shot tiles: stacked or one line, by measurement ────────
// A tile keeps today's stacked label-over-value while it is tall enough for
// both lines. When the page's cards and a short viewport leave it too short,
// the stacked value grows over its label (its clamp is width- and
// viewport-based, not tile-based): the tile then runs one line — label left,
// value right, vertically centred — and the value's font gives way to the
// tile's box, never the reverse. The value keeps its priority (it never
// shrinks by itself, and its right edge stays at the tile's right padding);
// the label yields first and ellipsizes. Decided by measuring the tile on
// screen, never by the phone model: the same tiles stack on a tall page and
// run one line on a short one, in every card level and on every screen.
function fitMetricTiles() {
  const host = $("last-metrics");
  // The page renders before it is on screen: a zero-measured tile says
  // nothing, and showApp fits again once the app is up.
  if (!host || !host.offsetParent) return;
  for (const tile of host.querySelectorAll(".metric")) {
    if (tile.hidden) continue;
    const label = tile.querySelector(".metric-label");
    const value = tile.querySelector(".metric-value");
    if (!label || !value) continue;
    // Reset to the stacked layout and the CSS value size before measuring:
    // a previous fit must not feed back into this one.
    tile.classList.remove("tight");
    value.style.fontSize = "";
    const cs = getComputedStyle(tile);
    const contentW =
      tile.clientWidth -
      (parseFloat(cs.paddingLeft) || 0) -
      (parseFloat(cs.paddingRight) || 0);
    const contentH =
      tile.clientHeight -
      (parseFloat(cs.paddingTop) || 0) -
      (parseFloat(cs.paddingBottom) || 0);
    if (contentW <= 0 || contentH <= 0) continue;
    const labelH = label.getBoundingClientRect().height;
    const valueH = value.getBoundingClientRect().height;
    if (labelH + valueH <= contentH + 0.5) continue; // tall enough: stacked
    // Too short for the stack: one line, and the value shrinks to the box.
    tile.classList.add("tight");
    let fontSize = parseFloat(getComputedStyle(value).fontSize) || 0;
    for (let i = 0; i < 6 && fontSize > 10; i++) {
      value.style.fontSize = `${fontSize}px`;
      const box = value.getBoundingClientRect();
      const scale = Math.min(
        box.height > contentH ? contentH / box.height : 1,
        box.width > contentW ? contentW / box.width : 1,
      );
      if (scale >= 0.999) break;
      fontSize = Math.max(10, Math.floor(fontSize * scale * 10) / 10);
    }
  }
}

// The shot a button points at is looked up at tap time, never kept from the
// render that made it: a new shot must never open the previous shot's video.
function shotById(id) {
  if (!state) return null;
  if (state.last_shot && state.last_shot.id === id) return state.last_shot;
  return state.shots.find((shot) => shot.id === id) || null;
}

function videoButton(shotId, video) {
  const ready = video.status === "ready";
  const button = element("button", "button video-btn");
  button.type = "button";
  if (video.status === "downloading") {
    button.appendChild(document.createTextNode(`${video.label} — downloading…`));
  } else if (ready) {
    button.appendChild(document.createTextNode(video.label));
  } else {
    // Unavailable: the name on one line, with a small "no video" beside it.
    button.appendChild(document.createTextNode(video.label));
    button.appendChild(element("small", "no-video", "no video"));
  }
  button.dataset.shot = shotId;
  button.dataset.angle = String(video.angle);
  button.disabled = !live || !ready;
  button.addEventListener("click", () => {
    const shot = shotById(shotId);
    if (shot) openVideo(shot, video.angle, video.label, false);
  });
  return button;
}

// Both buttons of a shot carry the widest one's width, so the pair reads as
// one group and neither label ever leaves its button or the card.
function equalVideoWidths(container) {
  const buttons = [...container.querySelectorAll(".video-btn")];
  for (const b of buttons) b.style.width = "";
  if (buttons.length < 2) return;
  const width = Math.max(...buttons.map((b) => b.scrollWidth));
  // A hidden subtree measures zero: keep the natural widths then, and let the
  // next visible render (showApp, resize) equalise for real.
  if (width <= 0) return;
  for (const b of buttons) b.style.width = `${width}px`;
}

function reEqualVideos() {
  equalVideoWidths($("last-videos"));
  for (const row of document.querySelectorAll(".shot-videos")) equalVideoWidths(row);
}

// The recent card shows whole rows only: no inner scrollbar, no half row.
// The card's capped height hides what does not fit; any space the page still
// has afterwards goes back into whole rows, so a big screen shows more.
function fitRecentList() {
  const list = $("home-shot-list");
  const card = $("home-recent-card");
  if (!list || !card || !list.offsetParent) return;
  const rows = [...list.children].filter((r) => r.classList.contains("shot-row"));
  for (const r of rows) r.style.display = "";
  list.style.maxHeight = "";
  const lb = list.getBoundingClientRect().bottom;
  for (const r of rows) {
    if (r.getBoundingClientRect().bottom > lb + 1) r.style.display = "none";
  }
  const budget = window.innerHeight + 40;
  const doc = document.documentElement;
  // Slack goes back into whole rows; the cap steps aside so none is clipped.
  list.style.maxHeight = "none";
  for (const r of rows) {
    if (r.style.display !== "none") continue;
    r.style.display = "";
    if (doc.scrollHeight > budget) {
      r.style.display = "none";
      break;
    }
  }
}
window.addEventListener("resize", () => {
  reEqualVideos();
  fitRecentList();
  fitMetricTiles();
});

// Rows and their video buttons are reused in place, so a tap held across
// patches is never lost (item 7) and rows never duplicate. The same rows
// appear on the Shots page and, where there is room, below Last Shot.
const shotRowCache = new Map();
const homeRowCache = new Map();
function renderShots() {
  renderShotList($("shot-list"), shotRowCache);
  renderShotList($("home-shot-list"), homeRowCache);
  fitRecentList();
}
// Everything the unit measured for this shot, in the row's tap view: the
// fields in this device's own order (stored beside its look), the same
// rules as the Last Shot tiles, so the page never shows a different set in
// one place than in another.
function fillShotDetails(row, shot) {
  if (row.details === null) return;
  const table = deviceDisplay().table;
  const sig = JSON.stringify([shot.metrics, table]);
  if (sig === row.detailSig) return;
  row.detailSig = sig;
  clear(row.details);
  let shown = 0;
  for (const id of table) {
    const field = METRIC_FIELDS.find((f) => f[4] === id);
    if (!field) continue;
    const [label, key, digits, unit] = field;
    const raw = shot.metrics[key];
    if (metricUnmeasured(key, raw)) continue;
    const item = element("div", "detail-item");
    item.appendChild(element("span", "detail-label", label));
    const text = metricText(key, raw, digits);
    item.appendChild(
      element("span", "detail-value", unit ? `${text} ${unit}` : text),
    );
    row.details.appendChild(item);
    shown += 1;
  }
  // A shot the unit measured nothing for says so, instead of opening empty.
  if (shown === 0) {
    row.details.appendChild(
      element("p", "weak", "No measured values for this shot."),
    );
  }
}

// A short club tag for the collapsed row: "7 Iron" -> "7I", "Driver" -> "DR",
// "Pitching Wedge" -> "PW"; a code already short is kept (upper-cased).
function shotClubCode(club) {
  const name = String(club || "").trim();
  if (!name) return "?";
  if (name.length <= 3) return name.toUpperCase();
  const words = name.split(/[\s_-]+/).filter(Boolean);
  const num = /^\d+$/.test(words[0]) ? words[0] : "";
  if (num && words.length > 1) return (num + words[1][0]).toUpperCase();
  if (words.length > 1) return words.map((w) => w[0]).join("").slice(0, 3).toUpperCase();
  return name.slice(0, 2).toUpperCase();
}

// Carry, Total and Ball Speed: the collapsed row's three readable numbers.
function fillShotStats(row, shot) {
  const m = shot.metrics;
  const sig = JSON.stringify([m.carry, m.total, m.ball_speed]);
  if (sig === row.statsSig) return;
  row.statsSig = sig;
  clear(row.stats);
  for (const [label, key, digits, unit] of [
    ["Carry", "carry", 0, "yd"],
    ["Total", "total", 0, "yd"],
    ["Ball", "ball_speed", 0, "mph"],
  ]) {
    const item = element("span", "shot-stat");
    item.appendChild(element("small", "shot-stat-label", label));
    item.appendChild(element("b", "shot-stat-value", `${fmt(m[key], digits)} ${unit}`));
    row.stats.appendChild(item);
  }
}

function renderShotList(list, shotRowCache) {
  if (state.shots.length === 0) {
    shotRowCache.clear();
    clear(list);
    list.appendChild(element("p", "weak", "No shots yet."));
    return;
  }
  // The empty-state paragraph must not survive the first shot: the rows
  // are appended around it, and it would sit under them for good.
  const empty = list.querySelector("p.weak");
  if (empty) empty.remove();
  const seen = new Set();
  for (const shot of state.shots) {
    seen.add(shot.id);
    let row = shotRowCache.get(shot.id);
    if (!row) {
      const pill = element("span", "club-pill");
      const stats = element("div", "shot-stats");
      const main = element("div", "shot-main");
      main.appendChild(pill);
      main.appendChild(stats);
      const meta = element("div", "shot-meta");
      meta.hidden = true;
      const videos = element("div", "shot-videos");
      // The tap view exists from the first render and is filled with it:
      // a past shot must never open empty because the fill only ran while
      // the node did not exist yet.
      const details = element("div", "shot-details");
      details.hidden = true;
      row = {
        element: element("div", "shot-row"),
        pill,
        stats,
        meta,
        videos,
        videoSig: null,
        details,
        detailSig: null,
      };
      row.element.appendChild(main);
      row.element.appendChild(videos);
      row.element.appendChild(meta);
      row.element.appendChild(details);
      // Tap the row for everything the unit measured; the video buttons
      // keep their own taps.
      row.element.addEventListener("click", (event) => {
        if (event.target.closest(".video-btn")) return;
        row.details.hidden = !row.details.hidden;
        row.meta.hidden = row.details.hidden;
        row.element.classList.toggle("open", !row.details.hidden);
      });
      shotRowCache.set(shot.id, row);
      list.appendChild(row.element);
    }
    row.pill.textContent = shotClubCode(shot.club);
    row.pill.title = shot.club || "";
    fillShotStats(row, shot);
    // The shot number and time live in the expanded view only.
    row.meta.textContent = `Shot #${shot.number} · ${new Date(shot.created_at * 1000).toLocaleTimeString()}`;
    fillShotDetails(row, shot);
    // Rebuild the video buttons only when they actually change, so an in-place
    // patch does not replace a button mid-tap.
    const videoSig = JSON.stringify([live, shot.id, shot.videos.map((v) => [v.angle, v.status, v.label])]);
    if (videoSig !== row.videoSig) {
      row.videoSig = videoSig;
      clear(row.videos);
      // No video at all: no buttons; one clip: that button only.
      for (const video of shot.videos.filter(playable)) {
        row.videos.appendChild(videoButton(shot.id, video));
      }
      row.videos.hidden = row.videos.childElementCount === 0;
      equalVideoWidths(row.videos);
    }
  }
  for (const [id, row] of shotRowCache) {
    if (!seen.has(id)) { row.element.remove(); shotRowCache.delete(id); }
  }
  // Keep the DOM order in sync with the state order.
  let anchor = list.firstChild;
  for (const shot of state.shots) {
    const row = shotRowCache.get(shot.id);
    if (row.element !== anchor) list.insertBefore(row.element, anchor);
    else anchor = anchor.nextSibling;
  }
}

let choiceCache = new Map();
function renderSimulator() {
  const sim = state.simulator;
  const banner = $("sim-banner");
  // The words and the colour both come from the server's one table, the
  // same the desktop banner shows.
  const text = sim.status || "NOT CONNECTED";
  banner.textContent = text;
  // One line with an ellipsis: the title carries the whole text on hover.
  banner.title = text;
  banner.className = `status-banner ${toneClass(sim.tone)}`;
  const tournament = $("sim-tournament");
  tournament.textContent = sim.tournament === "off" ? "" : sim.tournament === "on" ? "Tournament" : "Tournament round";
  tournament.className = `pill ${sim.tournament}`;
  tournament.hidden = sim.tournament === "off";
  // The relay warning the desktop home shows also belongs on the page.
  $("sim-relay").hidden = !sim.relay_warning;
  $("sim-name").textContent = sim.name || "";
  $("sim-club-pill").textContent = `Club ${sim.club || "—"}`;
  $("sim-hand-pill").textContent = `Hand ${sim.handedness || "—"}`;
  const choices = $("sim-choices");
  choices.hidden = sim.phase !== "choosing" || sim.choices.length === 0;
  const signature = JSON.stringify(sim.choices.map((c) => [c.index, c.label]));
  if (signature === renderSimulator.lastSignature) return;
  renderSimulator.lastSignature = signature;
  clear(choices);
  for (const choice of sim.choices) {
    const button = element("button", "button choice", choice.label);
    button.type = "button";
    button.disabled = !live;
    button.addEventListener("click", () => action({ action: "simulatorChoose", index: choice.index }));
    choices.appendChild(button);
  }
}

let dismissedLinkWarning = "";

function renderMonitor() {
  const mon = state.monitor;
  // The name lives in a span inside the heading: the heading also carries
  // the Compact level's arrow, and a plain textContent write would eat it.
  $("monitor-title").querySelector(".card-name-text").textContent = mon.model || "Launch monitor";
  const banner = $("monitor-banner");
  // The words and the colour both come from the server's one table, the
  // same the desktop banner shows.
  const text = mon.status || "NOT CONNECTED";
  banner.textContent = text;
  // One line with an ellipsis: the title carries the whole text on hover.
  banner.title = text;
  banner.className = `status-banner ${toneClass(mon.tone)}`;
  $("monitor-battery-pill").textContent = `Batt ${mon.battery || "—"}`;
  // The bolt beside the battery while the unit charges, like the desktop
  // badge; its title says the charging state's own words.
  const charge = $("monitor-charge-pill");
  if (charge) {
    charge.hidden = mon.charging !== "charging";
    charge.title = mon.charging && mon.charging !== "unknown" ? mon.charging : "";
  }
  $("monitor-signal-pill").textContent = mon.signal ? `Sig ${mon.signal}` : "Sig —";
  const lw = $("link-warning");
  const lwText = $("link-warning-text");
  const lwBtn = $("link-warning-dismiss");
  if (lw && lwText && lwBtn) {
    if (!lwBtn.dataset.bound) {
      lwBtn.dataset.bound = "1";
      lwBtn.addEventListener("click", () => {
        if (state && state.monitor && state.monitor.link_warning) {
          const w = state.monitor.link_warning;
          dismissedLinkWarning = `${w.mode}:${w.message}`;
        }
        lw.hidden = true;
      });
    }
    const w = mon.link_warning;
    if (!w || !w.message) {
      dismissedLinkWarning = "";
      lw.hidden = true;
    } else {
      const key = `${w.mode}:${w.message}`;
      if (key === dismissedLinkWarning) {
        lw.hidden = true;
      } else {
        lwText.textContent = w.message;
        lw.className = `banner link-warning ${toneClass(w.tone)}`;
        lw.hidden = false;
      }
    }
  }
}

function renderLastShot() {
  const last = state.last_shot;
  $("last-club").textContent = last ? `${last.club || "?"} · #${last.number}` : "";
  // An empty Home card is a one-line promise, not a tall empty box.
  $("last-metrics").hidden = !last;
  $("last-empty").hidden = !!last;
  renderMetrics();
  const lastVideos = $("last-videos");
  // The id is part of the signature: a new shot with the same video states
  // must still rebuild its buttons.
  const signature = last ? JSON.stringify([last.id, live, last.videos.map((v) => [v.angle, v.status])]) : "none";
  if (signature === renderLastShot.lastSignature) return;
  renderLastShot.lastSignature = signature;
  clear(lastVideos);
  // A shot without any video shows no video buttons at all; one clip, that
  // button only. Downloading clips still show, on their way in.
  if (last) {
    for (const video of last.videos.filter(playable)) {
      lastVideos.appendChild(videoButton(last.id, video));
    }
  }
  lastVideos.hidden = lastVideos.childElementCount === 0;
  equalVideoWidths(lastVideos);
}

// Ready, or on the way in: the two states a video button stands for.
function playable(video) {
  return video.status === "ready" || video.status === "downloading";
}

// The settings model is its own load: the page fetches it when Settings is
// opened, after a write, and when the computer's settings revision moves —
// not with every shot.
let settingsModel = null;
let settingsLoading = false;

async function fetchSettings() {
  if (!live || settingsLoading) return;
  settingsLoading = true;
  try {
    const response = await fetchWithTimeout(
      "/api/settings",
      { credentials: "same-origin" },
      8000,
    );
    if (response.status === 401) {
      showPair("");
      return;
    }
    if (!response.ok) throw new Error("settings");
    settingsModel = await response.json();
    if (page === "settings") refreshSettingsUI();
  } catch {
    // The connection watchdog owns the retry; the page keeps what it has.
  } finally {
    settingsLoading = false;
  }
}

// The value one row sends back for its default (the Reset button).
function actionValueFor(value) {
  if (typeof value === "boolean") return { bool: value };
  if (typeof value === "number") return { number: value };
  if (Array.isArray(value)) {
    return { list: value.map((entry) => ({ id: entry.id, big: entry.big })) };
  }
  return { text: value };
}

// ── The settings pages: the main list, the pages, and the history between
// them. Everything the page draws comes from the computer's layout table
// (`settingsModel.pages`) and its typed rows (`settingsModel.sections`), so
// the placement is data and the script never guesses. Live updates redraw
// values in place: the user is never thrown off the open page, loses the
// scroll position or loses typed text.

let settingsView = null; // the open page's id, or null for the main list
let settingsSearch = "";
let settingsHighlight = null; // a field id a search result asked to highlight

// The rows this browser keeps for itself, captured once at boot: the page
// moves them into the This Phone pages and back out again, and the
// references (with their listeners) survive every render.
const settingsTemplates = {
  look: $("device-look-template"),
  videos: $("device-videos-template"),
  deviceLastshot: $("device-lastshot-template"),
  deviceTable: $("device-table-template"),
  update: $("update-card-template"),
};

// The icon set the list rows carry, one path per name (the mockup's set).
const SETTINGS_ICONS = {
  phone: '<rect x="7" y="3" width="10" height="18" rx="2"/><path d="M11 18h2"/>',
  radar: '<circle cx="12" cy="12" r="2"/><path d="M16 8a6 6 0 0 1 0 8M8 16a6 6 0 0 1 0-8M19 5a10 10 0 0 1 0 14M5 19A10 10 0 0 1 5 5"/>',
  sim: '<rect x="3" y="4" width="18" height="12" rx="2"/><path d="M8 20h8M12 16v4"/>',
  putt: '<path d="M8 21V3l10 4-10 4"/><ellipse cx="11" cy="21" rx="7" ry="1"/>',
  play: '<rect x="3" y="5" width="18" height="14" rx="3"/><path d="M10 9l5 3-5 3z"/>',
  chart: '<path d="M4 20V11M10 20V4M16 20v-7M22 20H2"/>',
  home: '<path d="M4 11l8-7 8 7v9H4z"/>',
  folder: '<path d="M3 6h6l2 3h10v10H3z"/>',
  gear: '<circle cx="12" cy="12" r="3"/><path d="M12 3v3M12 18v3M3 12h3M18 12h3M6 6l2 2M16 16l2 2M6 18l2-2M16 8l2-2"/>',
  tool: '<path d="M14 6a4 4 0 0 0 5 5l-9 9-4-4 9-9"/>',
};

function settingsIcon(name) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  const inner = document.createElementNS("http://www.w3.org/2000/svg", "g");
  for (const part of SETTINGS_ICONS[name] ? parseSvgParts(SETTINGS_ICONS[name]) : []) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", part.tag);
    for (const [key, value] of Object.entries(part.attrs)) node.setAttribute(key, value);
    inner.appendChild(node);
  }
  svg.appendChild(inner);
  return svg;
}

// The icon paths are written as tiny markup in the table above; they are
// split into attribute lists here and built node by node, so the page keeps
// its textContent-only rule (no markup is ever injected into the document).
function parseSvgParts(source) {
  const parts = [];
  const re = /<(rect|circle|path|ellipse|g)([^>]*)\/?>/g;
  let match;
  while ((match = re.exec(source)) !== null) {
    const attrs = {};
    const attrRe = /([\w-]+)="([^"]*)"/g;
    let attr;
    while ((attr = attrRe.exec(match[2])) !== null) attrs[attr[1]] = attr[2];
    parts.push({ tag: match[1], attrs });
  }
  return parts;
}

function fieldMap() {
  const map = new Map();
  if (!settingsModel) return map;
  for (const section of settingsModel.sections) {
    for (const field of section.fields) map.set(field.id, field);
  }
  return map;
}

function pageById(id) {
  if (!settingsModel) return null;
  return settingsModel.pages.find((page) => page.id === id) || null;
}

// The one-line summary a list row shows: the live values that say at a
// glance what the page holds. Empty on a short landscape (the CSS hides it).
function pageSummary(page) {
  const fields = fieldMap();
  const value = (id) => {
    const field = fields.get(id);
    if (!field) return "";
    if (field.value === null || field.value === undefined) return "";
    if (field.kind === "choice") {
      const option = field.options.find((o) => o.value === field.value);
      return option ? option.label : "";
    }
    if (field.kind === "bool") return field.value === true ? "On" : "Off";
    return String(field.value);
  };
  switch (page.id) {
    case "this-phone": {
      const look = deviceLook();
      const appearance = state ? state.appearance : null;
      const level = appearance && Array.isArray(appearance.levels)
        ? appearance.levels.find((l) => l.id === look.level)
        : null;
      // The resolved brightness, not the stored picker value: with "Follow
      // PC" the computer decides, and the stored value would say Dark while
      // the page renders Light.
      const resolved = resolveLook(look, appearance);
      const isDark = resolved ? resolved.dark : look.dark !== "light";
      const word = isDark ? "Dark" : "Light";
      const builtin = appearance && Array.isArray(appearance.builtin)
        && appearance.builtin.some((t) => t.id === look.theme);
      const custom = appearance && Array.isArray(appearance.custom)
        && appearance.custom.some((t) => t.id === look.theme);
      const followsPc = look.theme === "pc" || !(builtin || custom);
      const brightness = followsPc ? `Follow PC (${word})` : word;
      return `${brightness} · ${level ? level.label : "Auto contrast"}`;
    }
    case "monitor": {
      const model = value("rapsodoModel") || value("sgoModel");
      const mode = value("mlm2proConnectionMode") || value("mlm2xproConnectionMode");
      return [model, mode].filter(Boolean).join(" · ");
    }
    case "simulator": {
      const name = value("simulator");
      const auto = value("autoConnect") === "On" ? "Connects automatically" : "";
      return [name, auto].filter(Boolean).join(" · ");
    }
    case "putting": {
      const on = value("puttingEnabled") === "On";
      return on ? "On · Built-in camera tracking" : "Off";
    }
    case "replay":
      return value("autoOpenReplay") === "On"
        ? "Opens after each shot"
        : "Open after each shot";
    case "lastshot":
      return "Values, drawings, videos";
    case "home":
      return "Cards and shot table";
    case "storage":
      return value("groupShotsBySession") === "On" ? "Saved by session" : "One folder per shot";
    case "app":
      return "Theme, zoom, updates";
    case "advanced":
      return "Logs and troubleshooting";
    default:
      return "";
  }
}

function renderSettingsList() {
  const host = $("settings-list");
  clear(host);
  if (!settingsModel) return;
  const query = settingsSearch.trim().toLowerCase();
  if (query) {
    renderSettingsResults(host, query);
    return;
  }
  const groups = [
    ["device", ""],
    ["core", ""],
    ["computer", "On the computer"],
  ];
  for (const [group, title] of groups) {
    const pages = settingsModel.pages.filter((page) => page.list_group === group);
    if (pages.length === 0) continue;
    if (title) host.appendChild(element("div", "set-head", title));
    else host.appendChild(element("div", "set-gap"));
    const card = element("div", "set-group");
    for (const page of pages) {
      const row = element("button", "set-row" + (settingsView === page.id ? " sel" : ""));
      row.type = "button";
      if (page.icon) {
        // The coloured square the mockup shows: the hue per category comes
        // from the theme's variables (app.css), the glyph stays the
        // theme's strong colour.
        const icon = element("span", "set-icon cat-" + page.icon);
        icon.appendChild(settingsIcon(page.icon));
        row.appendChild(icon);
      }
      const text = element("span", "set-text");
      text.appendChild(element("span", "set-name", page.title));
      const sub = pageSummary(page);
      if (sub) text.appendChild(element("span", "set-sub", sub));
      row.appendChild(text);
      row.appendChild(element("span", "set-chev", "›"));
      row.addEventListener("click", () => openSettingsPage(page.id, true));
      card.appendChild(row);
    }
    host.appendChild(card);
  }
}

// The search: every row of the computer's table plus this device's own rows,
// each result saying where it lives; a tap opens that page and highlights
// the row.
function renderSettingsResults(host, query) {
  const fields = fieldMap();
  const results = [];
  const locationOf = (fieldId) => {
    for (const page of settingsModel.pages) {
      for (const group of page.groups) {
        if (group.fields.includes(fieldId)) return page.title;
      }
      if (page.segment === fieldId) return page.title;
    }
    return "Settings";
  };
  for (const section of settingsModel.sections) {
    for (const field of section.fields) {
      const haystack = [
        field.label,
        field.id,
        field.note,
        ...field.options.map((o) => o.label),
      ]
        .join(" ")
        .toLowerCase();
      if (haystack.includes(query)) {
        results.push({
          name: field.label,
          where: locationOf(field.id),
          field: field.id,
          page: pageForField(field.id),
        });
      }
    }
  }
  // This device's own rows are searchable too, though no computer row is.
  for (const [name, where, page] of [
    ["Theme", "This Phone", "this-phone"],
    ["Dark or light", "This Phone", "this-phone"],
    ["Contrast", "This Phone", "this-phone"],
    ["Text size", "This Phone", "this-phone"],
    ["Font size", "This Phone", "this-phone"],
    ["Last Shot values", "This Phone", "device-lastshot-values"],
    ["Shot rows", "This Phone", "device-table-values"],
    ["Automatic videos", "This Phone", "this-phone"],
  ]) {
    if (name.toLowerCase().includes(query)) {
      results.push({ name, where, field: null, page });
    }
  }
  if (results.length === 0) {
    host.appendChild(element("p", "message", "Nothing matches that search."));
    return;
  }
  const card = element("div", "set-group");
  for (const result of results.slice(0, 60)) {
    const row = element("button", "set-row");
    row.type = "button";
    const text = element("span", "set-text");
    text.appendChild(element("span", "set-name", result.name));
    text.appendChild(element("span", "set-sub", result.where));
    row.appendChild(text);
    row.appendChild(element("span", "set-chev", "›"));
    row.addEventListener("click", () => {
      settingsHighlight = result.field;
      openSettingsPage(result.page, true);
    });
    card.appendChild(row);
  }
  host.appendChild(card);
}

function pageForField(fieldId) {
  for (const page of settingsModel.pages) {
    for (const group of page.groups) {
      if (group.fields.includes(fieldId)) return page.id;
    }
    if (page.segment === fieldId) return page.id;
  }
  return "this-phone";
}

// The open page's view: the list and the page, in the shell's two panes.
function applySettingsPanes() {
  const wide = window.innerWidth >= 700;
  const shell = $("settings-shell");
  shell.classList.toggle("split", wide && settingsView !== null);
  const listPane = $("settings-list-pane");
  const detailPane = $("settings-detail-pane");
  if (wide) {
    listPane.hidden = false;
    detailPane.hidden = false;
  } else {
    listPane.hidden = settingsView !== null;
    detailPane.hidden = settingsView === null;
  }
}

function openSettingsPage(id, push) {
  // Only the step from the list into a page pushes a history entry; going
  // deeper rewrites that one entry, so the browser's Back (and the swipe)
  // leaves Settings in one step and never replays the menus visited.
  const fromList = settingsView === null;
  settingsView = id;
  if (push) {
    if (fromList) history.pushState({ mlm2proSettings: id }, "");
    else history.replaceState({ mlm2proSettings: id }, "");
  }
  renderSettingsTab();
}

function closeSettingsPage() {
  settingsView = null;
  settingsHighlight = null;
  renderSettingsTab();
}

// One entry the pages push is what the browser's Back (and the swipe) pops:
// the popstate handler below walks it. The card popup pushes its own entries
// and closes on them first, so the two never fight.
window.addEventListener("popstate", (event) => {
  const state = event.state;
  if (state && state.mlm2proSettings !== undefined) {
    settingsView = state.mlm2proSettings || null;
    if (page === "settings") renderSettingsTab();
    return;
  }
  if (page === "settings" && settingsView !== null) {
    settingsView = null;
    renderSettingsTab();
  }
});

$("settings-back").addEventListener("click", () => {
  if (settingsView === null) return;
  const current = pageById(settingsView);
  const parent = current && current.parent ? pageById(current.parent) : null;
  // One level up: the parent page, never the browser's history.
  if (parent) {
    settingsHighlight = null;
    openSettingsPage(parent.id, true);
    return;
  }
  // A top-level page: back to the list. The entry the open pushed goes with
  // it (when it is still the current one), so the browser's Back stays even.
  if (history.state && history.state.mlm2proSettings !== undefined) history.back();
  else closeSettingsPage();
});

function renderSettingsTab() {
  if (!settingsModel) return;
  applySettingsPanes();
  renderSettingsList();
  renderSettingsPage();
  // Disabled while offline, like every other control on the page.
  for (const input of document.querySelectorAll(
    "#settings-list input, #settings-page input, #settings-page select, #settings-page button",
  )) {
    if (input.type === "search") continue;
    input.disabled = !live;
  }
}

// Redraw the whole settings tab in place: values move, the open page stays,
// the scroll positions and the focused control survive the redraw.
// keepDraft=false is a refused write: the control goes back to the computer's
// value instead of keeping what was typed. Otherwise the redraw waits while a
// password box has the focus or a value-list drag runs (the draft or the drag
// would be lost) and runs once they end.
let settingsRefreshDeferred = false;
function refreshSettingsUI(keepDraft = true) {
  if (page !== "settings") return;
  const active = document.activeElement;
  const editingSecret = !!(active && active.dataset && active.dataset.writeOnly);
  if (valueListDragging || (keepDraft && editingSecret)) {
    settingsRefreshDeferred = true;
    return;
  }
  settingsRefreshDeferred = false;
  const listScroll = $("settings-list-pane").scrollTop;
  const detailScroll = $("settings-detail-pane").scrollTop;
  const focused = document.activeElement;
  const focusedId = focused && focused.id ? focused.id : null;
  const focusedValue =
    keepDraft && focused && "value" in focused ? focused.value : null;
  renderSettingsTab();
  $("settings-list-pane").scrollTop = listScroll;
  $("settings-detail-pane").scrollTop = detailScroll;
  if (focusedId) {
    const again = $(focusedId);
    if (again && focusedValue !== null && "value" in again) again.value = focusedValue;
    if (again && typeof again.focus === "function") again.focus();
  }
}

$("settings-search").addEventListener("input", () => {
  settingsSearch = $("settings-search").value;
  renderSettingsList();
});

// ── One page of the settings shell ──────────────────────────────────────────
// The groups of the layout table, in order: a heading (or a gap when the
// design has none), the inset card of rows, the one-line footnote. Rows are
// drawn from the computer's typed fields; the device's own rows are the
// static templates the page moves in.

function renderSettingsPage() {
  const host = $("settings-page");
  clear(host);
  if (!settingsModel) return;
  const page = pageById(settingsView);
  if (!page) {
    // Split view with nothing selected: the nav shows no stale page.
    $("settings-title").textContent = "";
    $("settings-back").hidden = true;
    return;
  }
  // The Back bar: named after the parent, "Settings" from a top-level page.
  const parent = page.parent ? pageById(page.parent) : null;
  const back = $("settings-back");
  $("settings-back-label").textContent = parent ? parent.title : "Settings";
  const wide = window.innerWidth >= 700;
  back.hidden = wide && !parent;
  $("settings-title").textContent = page.title;
  const fields = fieldMap();
  settingRow.handoffPlaced = false; // the certificate note rides once per page
  settingsPageChanged = false; // the footnote rides once per page with changes
  // A segmented row first (the replay stats' size), then the groups.
  if (page.segment) {
    const field = fields.get(page.segment);
    if (field) host.appendChild(segmentRow(field));
  }
  for (const group of page.groups) {
    // A group whose rows are all hidden for this unit shows no empty heading.
    if (
      !group.list && !group.device && group.fields.length > 0 &&
      !group.fields.some((f) => fields.has(f)) &&
      !group.navs.some((n) => pageHasRows(n.page, fields))
    ) continue;
    if (group.title) host.appendChild(element("div", "set-head", group.title));
    else host.appendChild(element("div", "set-gap"));
    // A value list brings its own Shown / Hidden cards; the device's lists
    // are the static templates the page moves in.
    if (group.list) {
      if (group.device === "device-lastshot") {
        host.appendChild(settingsTemplates.deviceLastshot);
        renderDeviceDisplay();
      } else if (group.device === "device-table") {
        host.appendChild(settingsTemplates.deviceTable);
        renderDeviceDisplay();
      }
      for (const id of group.fields) {
        const field = fields.get(id);
        if (!field) continue; // the condition hides it on the computer
        host.appendChild(valueListView(
          field.options,
          Array.isArray(field.value) ? field.value : [],
          field.big,
          (entries) =>
            confirmWrite(field, () =>
              action({
                action: "setSetting",
                id: field.id,
                value: { list: entries.map((e) => ({ id: e.id, big: e.big })) },
              }),
            ),
        ));
        addListReset(host, field);
      }
      if (group.note) host.appendChild(element("div", "set-foot", group.note));
      continue;
    }
    const card = element("div", "set-group");
    if (group.device === "look") {
      card.appendChild(settingsTemplates.look);
      renderDeviceLook();
    } else if (group.device === "videos") {
      card.appendChild(settingsTemplates.videos);
      syncAutoVideoControls();
    }
    for (const id of group.fields) {
      const field = fields.get(id);
      if (!field) continue; // the condition hides it on the computer
      card.appendChild(settingRow(field));
    }
    for (const nav of group.navs) {
      // A page with no row on this computer's unit is not offered.
      if (!pageHasRows(nav.page, fields)) continue;
      card.appendChild(navRow(nav, page));
    }
    host.appendChild(card);
    if (group.note) host.appendChild(element("div", "set-foot", group.note));
  }
  if (settingsPageChanged) {
    host.appendChild(
      element("div", "set-foot", "A bar at the left = changed. Tap the name to see the default."),
    );
  }
  if (page.update_card) host.appendChild(settingsTemplates.update);
  // A search result asked for a highlight: bring the row to the eye once.
  if (settingsHighlight) {
    const row = host.querySelector(`[data-field="${settingsHighlight}"]`);
    if (row) {
      row.classList.add("flash");
      row.scrollIntoView({ block: "center" });
      setTimeout(() => row.classList.remove("flash"), 1600);
    }
    settingsHighlight = null;
  }
}

// A row of the page: name on the left, the control on the right. Bool is a
// switch, choice the native select, number and text editable in place, the
// write-only password a Saved / Not set tap-to-edit, a locked row the
// computer's own words, and an HTTPS-only row met over plain HTTP offers to
// continue over HTTPS. Every row that differs from the default carries the
// ↺ that puts the default back.
function settingRow(field) {
  const row = element("div", "set-row" + (field.kind === "bool" ? " check" : ""));
  row.dataset.field = field.id;
  const name = element("span", "set-row-name", field.label);
  row.appendChild(name);
  if (field.value === null) {
    // A compact row: the short reason on the right. One "Continue over
    // HTTPS" offer with its certificate note per page, under the first
    // secure row.
    row.appendChild(
      element("span", "set-locked", field.secure ? "Needs HTTPS" : "Set on the computer"),
    );
    if (field.secure && httpsHandoffAvailable() && !settingRow.handoffPlaced) {
      settingRow.handoffPlaced = true;
      row.appendChild(handoffRow("Continue over HTTPS", true));
    }
    return row;
  }
  if (field.write_only) {
    // A password: the value never goes back out; the page says what the
    // computer holds (Saved / Not set) and the tap edits a fresh one.
    const wrap = element("span", "set-plain-wrap");
    wrap.appendChild(
      element("span", "set-plain", typeof field.value === "string" ? field.value : "Not set"),
    );
    const edit = element("button", "set-value-link", "Change");
    edit.addEventListener("click", () => {
      const input = element("input");
      input.type = "text";
      input.id = `setting-${field.id}`;
      input.dataset.writeOnly = "1";
      row.replaceChild(input, edit);
      input.focus();
      input.addEventListener("blur", () => {
        if (settingsRefreshDeferred) refreshSettingsUI();
      });
      input.addEventListener("change", () => {
        const value = input.value;
        if (value) {
          confirmWrite(field, () =>
            action({ action: "setSetting", id: field.id, value: { text: value } }).then(() =>
              refreshSettingsUI(false),
            ),
          );
        } else {
          refreshSettingsUI(false);
        }
      });
    });
    row.appendChild(wrap);
    row.appendChild(edit);
    if (field.note) row.appendChild(element("div", "set-note", field.note));
    return row;
  }
  if (field.kind === "bool") {
    const sw = element("button", "set-switch" + (field.value === true ? " on" : ""));
    sw.type = "button";
    sw.setAttribute("role", "switch");
    sw.setAttribute("aria-checked", String(field.value === true));
    sw.setAttribute("aria-label", field.label);
    sw.addEventListener("click", () => {
      const next = field.value !== true;
      confirmWrite(field, () =>
        action({ action: "setSetting", id: field.id, value: { bool: next } }),
      );
    });
    row.appendChild(sw);
  } else if (field.kind === "choice") {
    // The mockup's pick: the value as plain dim text with a small up/down
    // chevron; the native select sits transparent over the whole row, so
    // the row stays the tap target and the picker is still the picker.
    const chosen = field.options.find((o) => o.value === field.value);
    row.appendChild(element("span", "set-value", chosen ? chosen.label : ""));
    row.appendChild(element("span", "set-chev-pick"));
    const select = element("select");
    select.id = `setting-${field.id}`;
    select.setAttribute("aria-label", field.label);
    for (const option of field.options) {
      const node = element("option", "", option.label);
      node.value = option.value;
      node.selected = option.value === field.value;
      select.appendChild(node);
    }
    select.addEventListener("change", () => {
      const value = select.value;
      confirmWrite(field, () =>
        action({ action: "setSetting", id: field.id, value: { text: value } }),
      );
    });
    row.appendChild(select);
  } else if (field.kind === "number") {
    const input = element("input");
    input.type = "number";
    input.step = "any";
    input.id = `setting-${field.id}`;
    input.value = String(field.value ?? 0);
    input.addEventListener("change", () => {
      const value = Number(input.value);
      if (Number.isFinite(value)) {
        confirmWrite(field, () =>
          action({ action: "setSetting", id: field.id, value: { number: value } }),
        );
      }
    });
    row.appendChild(input);
    // The mockup keeps the unit beside the number ("10 s", "98 %").
    if (field.unit) row.appendChild(element("span", "set-unit", field.unit));
  } else {
    const input = element("input");
    input.type = "text";
    input.id = `setting-${field.id}`;
    input.value = String(field.value ?? "");
    input.addEventListener("change", () => {
      const value = input.value;
      if (value) {
        confirmWrite(field, () =>
          action({ action: "setSetting", id: field.id, value: { text: value } }),
        );
      }
    });
    row.appendChild(input);
  }
  // The ↺ sits beside the value, before the footnote under the row.
  addReset(row, field);
  if (field.note) row.appendChild(element("div", "set-note", field.note));
  return row;
}

// The changed-row mark and its reset: a bar at the row's left edge (painted,
// so nothing shifts) and a name tap that opens one extra line under the row
// — "Default: <value>" with the Reset that puts it back. Tapping the name
// again, or another name, closes the line. Unchanged rows carry neither, and
// a password never shows a default.
let resetOpenField = null;
let settingsPageChanged = false;

function defaultValueText(field) {
  const d = field.default;
  if (typeof d === "boolean") return d ? "On" : "Off";
  if (Array.isArray(d)) return `${d.length} entries`;
  const s = String(d);
  return s.length > 40 ? `${s.slice(0, 37)}…` : s;
}

function addReset(row, field) {
  if (field.default === null || field.default === undefined) return;
  if (JSON.stringify(field.default) === JSON.stringify(field.value)) return;
  settingsPageChanged = true;
  row.classList.add("changed");
  // The name area becomes the tap target: a real button, finger-sized with
  // the row, and it never toggles the row's own control.
  const name = row.querySelector(".set-row-name");
  if (name) {
    const btn = element("button", "set-row-name set-name-btn", field.label);
    btn.type = "button";
    btn.id = `setting-${field.id}-name`;
    btn.setAttribute("aria-expanded", resetOpenField === field.id ? "true" : "false");
    btn.addEventListener("click", () => {
      resetOpenField = resetOpenField === field.id ? null : field.id;
      refreshSettingsUI();
    });
    name.replaceWith(btn);
  }
  if (resetOpenField !== field.id) return;
  const line = element("div", "set-reset-line");
  line.appendChild(element("span", "set-reset-default", `Default: ${defaultValueText(field)}`));
  const reset = element("button", "set-reset-btn", "Reset");
  reset.type = "button";
  reset.addEventListener("click", () => {
    confirmWrite(field, () =>
      action(
        { action: "setSetting", id: field.id, value: actionValueFor(field.default) },
        true,
      ).then((res) => {
        if (!res.ok) toast(res.error);
        refreshSettingsUI(false);
      }),
    );
  });
  line.appendChild(reset);
  row.appendChild(line);
}

// The value list page's ↺, under the list: the whole list back to the
// default document's, in its own little card.
function addListReset(host, field) {
  if (field.default === null || field.default === undefined) return;
  if (JSON.stringify(field.default) === JSON.stringify(field.value)) return;
  const card = element("div", "set-group");
  const row = element("div", "set-row");
  row.appendChild(element("span", "set-row-name", "Put back the default list"));
  const button = element("button", "reset-round", "↺");
  button.type = "button";
  button.title = "Put back the default values";
  button.addEventListener("click", () => {
    confirmWrite(field, () =>
      action({
        action: "setSetting",
        id: field.id,
        value: actionValueFor(field.default),
      }),
    );
  });
  row.appendChild(button);
  card.appendChild(row);
  host.appendChild(card);
}

// True when the page (or one of its own nav targets) shows at least one row.
function pageHasRows(id, fields) {
  const target = pageById(id);
  if (!target) return false;
  return target.groups.some(
    (g) =>
      // A device block or a group of its own content is always there.
      g.device ||
      (g.fields.length === 0 && g.navs.length === 0) ||
      g.fields.some((f) => fields.has(f)) ||
      g.navs.some((n) => pageHasRows(n.page, fields)),
  );
}

// A nav row: the name on the left, a chevron on the right, the page opens.
function navRow(nav, page) {
  const row = element("button", "set-row");
  row.type = "button";
  row.appendChild(element("span", "set-row-name", nav.label));
  row.appendChild(element("span", "set-chev", "›"));
  row.addEventListener("click", () => openSettingsPage(nav.page, true));
  return row;
}

// The three-way segmented control (the replay stats' size).
function segmentRow(field) {
  const wrap = element("div", "set-segment-wrap");
  const seg = element("div", "segmented");
  seg.setAttribute("role", "group");
  seg.setAttribute("aria-label", field.label);
  for (const option of field.options) {
    const button = element(
      "button",
      "seg" + (option.value === field.value ? " selected" : ""),
      option.label,
    );
    button.type = "button";
    button.setAttribute("aria-pressed", String(option.value === field.value));
    button.addEventListener("click", () => {
      const value = option.value;
      confirmWrite(field, () =>
        action({ action: "setSetting", id: field.id, value: { text: value } }),
      );
    });
    seg.appendChild(button);
  }
  wrap.appendChild(seg);
  if (field.note) wrap.appendChild(element("div", "set-foot", field.note));
  return wrap;
}

// A row marked "confirm" asks before the write goes out; the desktop's own
// confirmed switches work the same way.
let pendingConfirm = null;
function confirmWrite(field, run) {
  if (!field.confirm) {
    run();
    return;
  }
  pendingConfirm = run;
  $("confirm-text").textContent = `${field.label} — change this setting?`;
  $("confirm-dialog").hidden = false;
  $("confirm-ok").focus();
}
function closeConfirm() {
  pendingConfirm = null;
  $("confirm-dialog").hidden = true;
  // A cancelled write must not leave the control flipped: redraw the rows
  // from the state that is really on the computer.
  if (state) refreshSettingsUI();
}
$("confirm-cancel").addEventListener("click", closeConfirm);
$("confirm-ok").addEventListener("click", () => {
  const run = pendingConfirm;
  closeConfirm();
  if (run) run();
});

// The automatic videos are this device's preference, not the computer's:
// they live in localStorage, so the computer's settings never change and a
// fresh page starts with them off.
const AUTO_VIDEO_KEY = "mlm2pro-automatic-videos";

function autoVideoSettings() {
  try {
    const raw = JSON.parse(localStorage.getItem(AUTO_VIDEO_KEY) || "{}");
    return {
      on: raw.on === true,
      angle: raw.angle === "2" || raw.angle === "0" ? raw.angle : "1",
      close: raw.close === true,
    };
  } catch {
    return { on: false, angle: "1", close: false };
  }
}

function saveAutoVideoSettings(next) {
  localStorage.setItem(AUTO_VIDEO_KEY, JSON.stringify(next));
}

// The automatic-videos rows live in the page as static markup (the
// This Phone page moves the template in); these listeners keep the controls
// and this browser's memory in step.
function syncAutoVideoControls() {
  const saved = autoVideoSettings();
  const on = $("setting-auto-videos");
  const angleRow = $("setting-auto-videos-angle-row");
  const close = $("setting-auto-videos-close");
  if (!on || !angleRow || !close) return;
  on.checked = saved.on;
  close.checked = saved.close;
  angleRow.hidden = !saved.on;
  for (const button of angleRow.querySelectorAll("button")) {
    button.classList.toggle("selected", button.dataset.angle === saved.angle);
    button.setAttribute("aria-pressed", String(button.dataset.angle === saved.angle));
  }
  for (const input of [on, close]) input.disabled = !live;
}
$("setting-auto-videos").addEventListener("change", () => {
  const next = autoVideoSettings();
  next.on = $("setting-auto-videos").checked;
  saveAutoVideoSettings(next);
  syncAutoVideoControls();
});
$("setting-auto-videos-close").addEventListener("change", () => {
  const next = autoVideoSettings();
  next.close = $("setting-auto-videos-close").checked;
  saveAutoVideoSettings(next);
});
for (const button of document.querySelectorAll("#setting-auto-videos-angle-row button")) {
  button.addEventListener("click", () => {
    const next = autoVideoSettings();
    next.angle = button.dataset.angle;
    saveAutoVideoSettings(next);
    syncAutoVideoControls();
  });
}

// ── This device's own look: its theme and its contrast ─────────────────────
//
// The Settings page's "This device" block. Like the automatic-video
// preference and the collapsed sections it lives in localStorage, so the
// computer's settings never change and no write ever goes out. The colours
// come from the read model's `appearance` table — computed in Rust with the
// desktop's own palette code — and are applied as CSS variables, so the
// strict CSP stays as strict as it was and every name goes in through
// textContent only.

// This device's text size: a factor in the --font-scale CSS variable that
// every plain px font-size in app.css is multiplied by. Stored in this
// browser's look entry like the theme; no PC setting, no specs row.
const FONT_SIZES = [
  { id: "90", label: "Small", scale: 0.9 },
  { id: "100", label: "Default", scale: 1 },
  { id: "115", label: "Large", scale: 1.15 },
  { id: "130", label: "Larger", scale: 1.3 },
  { id: "150", label: "Largest", scale: 1.5 },
];

const DEVICE_LOOK_KEY = "mlm2pro-device-look";
const DEVICE_PAINT_KEY = "mlm2pro-device-paint";
// This device's own display choices: which Last Shot values show, in which
// order and how big, and which fields the shot rows show. Stored in this
// browser alone, beside the device's look; the computer's lists stay the
// computer's and keep editing there.
const DEVICE_DISPLAY_KEY = "mlm2pro-device-display";

// The choices' defaults: every value in the app's own order, at normal
// size — what the page showed before the choices existed.
function deviceDisplayDefault() {
  return {
    lastShot: METRIC_FIELDS.map((f) => ({ id: f[4], big: false })),
    table: METRIC_FIELDS.map((f) => f[4]),
  };
}

// A stored choice is read tolerantly, like the desktop's: unknown ids drop,
// missing ones append in the app's order, a damaged store falls back to the
// defaults — the page never breaks on its own memory.
function deviceDisplay() {
  const def = deviceDisplayDefault();
  try {
    const raw = JSON.parse(localStorage.getItem(DEVICE_DISPLAY_KEY) || "null");
    if (!raw || typeof raw !== "object") return def;
    const known = new Set(METRIC_FIELDS.map((f) => f[4]));
    const seen = new Set();
    const lastShot = [];
    for (const entry of Array.isArray(raw.lastShot) ? raw.lastShot : []) {
      const id = entry && typeof entry.id === "string" ? entry.id : null;
      if (!id || !known.has(id) || seen.has(id)) continue;
      seen.add(id);
      lastShot.push({ id, big: entry.big === true });
    }
    for (const entry of def.lastShot) {
      if (!seen.has(entry.id)) lastShot.push(entry);
    }
    const tableSeen = new Set();
    const table = [];
    for (const id of Array.isArray(raw.table) ? raw.table : []) {
      if (typeof id !== "string" || !known.has(id) || tableSeen.has(id)) continue;
      tableSeen.add(id);
      table.push(id);
    }
    for (const id of def.table) if (!tableSeen.has(id)) table.push(id);
    return { lastShot, table };
  } catch {
    return def;
  }
}

function saveDeviceDisplay(next) {
  try {
    localStorage.setItem(DEVICE_DISPLAY_KEY, JSON.stringify(next));
  } catch {
    // A full or disabled store changes nothing on the page.
  }
  renderMetrics();
  renderShots();
  renderDeviceDisplay();
}

function deviceLook() {
  try {
    const raw = JSON.parse(localStorage.getItem(DEVICE_LOOK_KEY) || "null");
    return {
      theme: raw && typeof raw.theme === "string" ? raw.theme : "pc",
      dark: raw && raw.dark === "light" ? "light" : "dark",
      level: raw && typeof raw.level === "string" ? raw.level : "auto",
      style: raw && typeof raw.style === "string" ? raw.style : "pc",
      size: raw && FONT_SIZES.some((s) => s.id === raw.size) ? raw.size : "100",
    };
  } catch {
    return { theme: "pc", dark: "dark", level: "auto", style: "pc", size: "100" };
  }
}

function applyFontScale() {
  const pick = FONT_SIZES.find((s) => s.id === deviceLook().size) || FONT_SIZES[1];
  document.documentElement.style.setProperty("--font-scale", String(pick.scale));
}

// The six design style presets: the page's `data-style` values, in the
// desktop's order. The computer's own style travels in `appearance.pc`
// (`designStyle`); this device may carry its own ("Follow PC" is "pc").
const DESIGN_STYLES = [
  { id: "liquid-slate", label: "Liquid Slate" },
  { id: "nordic-precision", label: "Nordic Precision" },
  { id: "tour-broadcast", label: "Tour Broadcast" },
  { id: "obsidian-glass", label: "Obsidian Glass" },
  { id: "soft-studio", label: "Soft Studio" },
  { id: "tactical-pro", label: "Tactical Pro" },
];
// Styles that wear Apple Liquid Glass (frosted cards, floating pill bar).
const GLASS_STYLES = ["liquid-slate", "obsidian-glass", "soft-studio"];

// Follow PC (the default, and the fallback for an unknown stored style)
// paints the computer's style; any of the six paints its own.
function resolveStyle(look, appearance) {
  const known = (id) => DESIGN_STYLES.some((s) => s.id === id);
  let id = look && known(look.style) ? look.style : "pc";
  if (id === "pc") {
    const pc = appearance && appearance.pc ? appearance.pc.designStyle : null;
    id = known(pc) ? pc : "liquid-slate";
  }
  return { style: id, glass: GLASS_STYLES.includes(id) };
}

function applyStyle(resolved) {
  document.documentElement.dataset.style = resolved.style;
  document.documentElement.dataset.glass = resolved.glass ? "1" : "0";
}

function saveDeviceLook(next) {
  try {
    localStorage.setItem(DEVICE_LOOK_KEY, JSON.stringify(next));
  } catch {
    // A full or blocked storage: the look applies until the page closes.
  }
}

function prefersMoreContrast() {
  return !!(window.matchMedia && window.matchMedia("(prefers-contrast: more)").matches);
}

// The device's choice resolved against the read model. The same contract
// the Rust tests in src/web/tests.rs pin down (mirrored_resolve):
// - "Same as PC", or a stored choice that no longer exists, paints the
//   computer's own theme;
// - a contrast level the read model no longer carries falls back to Auto;
// - Auto is Enhanced when this device reports (prefers-contrast: more),
//   and otherwise the computer's own level. A picked level ignores both.
function resolveLook(look, appearance) {
  if (!appearance || !appearance.pc || !Array.isArray(appearance.builtin)) return null;
  let builtin = appearance.builtin.find((t) => t.id === look.theme) || null;
  let custom = appearance.custom.find((t) => t.id === look.theme) || null;
  const picked = look.theme !== "pc" && !!(builtin || custom);
  if (!picked) {
    builtin = appearance.builtin.find((t) => t.id === appearance.pc.theme) || null;
    custom = appearance.custom.find((t) => t.id === appearance.pc.theme) || null;
  }
  let level = look.level;
  if (level !== "auto" && !appearance.levels.some((l) => l.id === level)) level = "auto";
  if (level === "auto") level = prefersMoreContrast() ? "Enhanced" : appearance.pc.level;
  const index = appearance.levels.findIndex((l) => l.id === level);
  if (index < 0) return null;
  // Dark or light: the device's own choice for a built-in theme it picked
  // itself; the computer's for "Same as PC" and for the fallback; a custom
  // slot's own for a custom slot (its background decides, like on the PC).
  const dark = custom
    ? custom.dark !== false
    : picked
      ? look.dark !== "light"
      : appearance.pc.dark !== false;
  const palette = custom
    ? custom.levels[index]
    : dark
      ? builtin.dark[index]
      : builtin.light[index];
  if (!palette) return null;
  return { palette, dark, level };
}

// The last paint this device saw, kept in the browser: on a reload the
// script applies it before the first fetch, so the page does not flash the
// default theme while the read model is on its way. The read model wins
// whenever it differs. The write happens only when the paint really moved,
// not with every patch.
let lastSavedPaint = "";
function saveDevicePaint(palette, dark, level, style) {
  try {
    const next = JSON.stringify({ palette, dark, level, style });
    if (next === lastSavedPaint) return;
    lastSavedPaint = next;
    localStorage.setItem(DEVICE_PAINT_KEY, next);
  } catch {
    // Optional protection; a blocked storage just means the flash stays.
  }
}

function applyStoredPaint() {
  try {
    const raw = JSON.parse(localStorage.getItem(DEVICE_PAINT_KEY) || "null");
    if (!raw || !raw.palette) return;
    applyPalette(raw.palette, true, raw.dark !== false);
    if (typeof raw.level === "string") {
      document.documentElement.dataset.level = raw.level.toLowerCase();
    }
    if (raw.style) applyStyle(resolveStyle({ style: raw.style }, null));
  } catch {
    // Nothing stored yet, or damaged: the default paint stays until the
    // read model arrives.
  }
}

// The look the page paints with: the device's own choice when it resolves,
// the computer's palette otherwise. One function for the first paint, every
// patch and every device change — a PC edit reaches the device live, and a
// device change never waits for a round trip.
function applyLook() {
  if (!state) return;
  const resolved = resolveLook(deviceLook(), state.appearance);
  if (resolved) {
    applyPalette(resolved.palette, true, resolved.dark);
    document.documentElement.dataset.level = resolved.level.toLowerCase();
    const styled = resolveStyle(deviceLook(), state.appearance);
    applyStyle(styled);
    saveDevicePaint(resolved.palette, resolved.dark, resolved.level, styled.style);
  } else if (state.theme) {
    // The read model carries no appearance (it always does in this build):
    // the computer's own palette is the page's look.
    setTheme(state.theme);
    applyStyle(resolveStyle(deviceLook(), state.appearance));
    if (state.theme.high_contrast) document.documentElement.dataset.level = "high";
  }
}

// The "This device" block of the Settings page: its own theme and contrast
// rows, clearly apart from the computer's theme rows in the sections above.
// The options come from the read model; the pick and the resolved look live
// in this browser alone.
function rebuildSelect(select, options) {
  clear(select);
  for (const option of options) {
    const node = element("option", "", option.label);
    node.value = option.value;
    select.appendChild(node);
  }
}

function renderDeviceLook() {
  const themeSelect = $("device-theme");
  const contrastSelect = $("device-contrast");
  if (!themeSelect || !contrastSelect) return;
  const appearance = state ? state.appearance : null;
  if (!appearance || !appearance.pc || !appearance.levels) return;
  // Rebuild the option lists only when the read model's shape moved (a
  // custom slot renamed, say), so an open dropdown is never pulled away
  // mid-selection; the pick itself survives the rebuild.
  const signature = JSON.stringify([
    appearance.pc.theme,
    appearance.pc.level,
    appearance.levels,
    appearance.builtin.map((t) => t.id),
    appearance.custom.map((t) => [t.id, t.label]),
  ]);
  if (signature !== renderDeviceLook.signature) {
    renderDeviceLook.signature = signature;
    rebuildSelect(themeSelect, [
      { value: "pc", label: "Same as PC" },
      ...appearance.builtin.map((t) => ({ value: t.id, label: t.label })),
      ...appearance.custom.map((t) => ({ value: t.id, label: t.label })),
    ]);
    rebuildSelect($("device-style"), [
      { value: "pc", label: "Follow PC" },
      ...DESIGN_STYLES.map((s) => ({ value: s.id, label: s.label })),
    ]);
    rebuildSelect(contrastSelect, [
      { value: "auto", label: "Auto" },
      ...appearance.levels.map((l) => ({ value: l.id, label: l.label })),
    ]);
  }
  const look = deviceLook();
  const themeIds = [...themeSelect.options].map((o) => o.value);
  const levelIds = [...contrastSelect.options].map((o) => o.value);
  let changed = false;
  if (!themeIds.includes(look.theme)) {
    // A stored choice the read model does not carry: fall back to
    // "Same as PC", and put the fallback back so the row tells the truth.
    look.theme = "pc";
    changed = true;
  }
  if (!levelIds.includes(look.level)) {
    look.level = "auto";
    changed = true;
  }
  if (changed) saveDeviceLook(look);
  if (look.style !== "pc" && !DESIGN_STYLES.some((s) => s.id === look.style)) {
    look.style = "pc";
    saveDeviceLook(look);
  }
  const sizeSelect = $("device-fontsize");
  if (sizeSelect.options.length === 0) {
    rebuildSelect(sizeSelect, FONT_SIZES.map((s) => ({ value: s.id, label: s.label })));
  }
  sizeSelect.value = look.size;
  themeSelect.value = look.theme;
  contrastSelect.value = look.level;
  $("device-style").value = look.style;
  // The dark-or-light row belongs to a built-in theme the device picked
  // itself: "Same as PC" follows the computer, a custom slot follows its
  // background's luminance.
  const isBuiltin = appearance.builtin.some((t) => t.id === look.theme);
  $("device-dark-row").hidden = !isBuiltin;
  $("device-dark").value = look.dark;
  // The plain value text beside each transparent select.
  for (const [selId, valId] of [
    ["device-theme", "device-theme-value"],
    ["device-dark", "device-dark-value"],
    ["device-contrast", "device-contrast-value"],
    ["device-style", "device-style-value"],
    ["device-fontsize", "device-fontsize-value"],
  ]) {
    const sel = $(selId);
    const val = $(valId);
    if (sel && val) {
      val.textContent = sel.selectedOptions.length
        ? sel.selectedOptions[0].label
        : "";
    }
  }
}
renderDeviceLook.signature = "";

$("device-theme").addEventListener("change", () => {
  const next = deviceLook();
  next.theme = $("device-theme").value;
  saveDeviceLook(next);
  renderDeviceLook();
  applyLook();
});
$("device-dark").addEventListener("change", () => {
  const next = deviceLook();
  next.dark = $("device-dark").value === "light" ? "light" : "dark";
  saveDeviceLook(next);
  applyLook();
});
$("device-style").addEventListener("change", () => {
  const next = deviceLook();
  next.style = $("device-style").value;
  saveDeviceLook(next);
  renderDeviceLook();
  applyLook();
});
$("device-fontsize").addEventListener("change", () => {
  const next = deviceLook();
  next.size = $("device-fontsize").value;
  saveDeviceLook(next);
  renderDeviceLook();
  applyFontScale();
  // Text measured at the old size: fit the tiles and rows again.
  reEqualVideos();
  fitRecentList();
  fitMetricTiles();
});
applyFontScale();
$("device-contrast").addEventListener("change", () => {
  const next = deviceLook();
  next.level = $("device-contrast").value;
  saveDeviceLook(next);
  renderDeviceLook();
  applyLook();
});

// ── This device's display: its own value lists ─────────────────────────────
// The "This device" block's display rows: which Last Shot values show, in
// which order and how big, and which fields the shot rows show. Stored in
// this browser alone, beside the look; Reset puts the defaults back. The
// computer's own lists stay in the sections above and keep editing there.
// ── Value lists, on their own pages ─────────────────────────────────────────
// Shown values in order — a red minus, a drag handle, Big/Normal where the
// list carries it — and the hidden values below with a green plus. The one
// component draws the computer's lists (replay stats, last shot values, the
// two home lists) and this device's own two. The drag reorders by touch and
// mouse; the handle is a button, so the arrow keys move a value by keyboard.
let valueListDragging = false;

function valueListView(options, entries, big, onChange) {
  const shown = element("div", "value-list shown");
  const hidden = element("div", "value-list hidden");
  const byId = new Map(entries.map((entry) => [entry.id, entry]));
  const commit = (next) => onChange(next);
  const orderFromDom = () =>
    [...shown.children]
      .map((row) => entries.find((entry) => entry.id === row.dataset.value))
      .filter(Boolean);
  const handle = (row) => {
    const drag = element("button", "vl-drag", "≡");
    drag.type = "button";
    drag.setAttribute(
      "aria-label",
      `Reorder ${row.dataset.label}. Arrow keys move, drag moves.`,
    );
    let state = null;
    drag.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
      event.preventDefault();
      const rows = [...shown.children];
      const i = rows.indexOf(row);
      const j = event.key === "ArrowUp" ? i - 1 : i + 1;
      if (j < 0 || j >= rows.length) return;
      if (event.key === "ArrowUp") shown.insertBefore(row, rows[j]);
      else shown.insertBefore(row, rows[j].nextSibling);
      commit(orderFromDom());
    });
    drag.addEventListener("pointerdown", (event) => {
      event.preventDefault();
      state = { moved: false };
      valueListDragging = true;
      row.classList.add("dragging");
      try {
        drag.setPointerCapture(event.pointerId);
      } catch {
        // Older WebKit without capture: the drag still tracks on the row.
      }
    });
    drag.addEventListener("pointermove", (event) => {
      if (!state) return;
      state.moved = true;
      const rows = [...shown.children];
      let target = null;
      for (const r of rows) {
        const box = r.getBoundingClientRect();
        if (event.clientY >= box.top && event.clientY < box.bottom) {
          target = r;
          break;
        }
      }
      if (!target || target === row) return;
      const rowsNow = [...shown.children];
      if (rowsNow.indexOf(target) < rowsNow.indexOf(row)) {
        shown.insertBefore(row, target);
      } else {
        shown.insertBefore(row, target.nextSibling);
      }
    });
    const end = () => {
      if (!state) return;
      const moved = state.moved;
      state = null;
      valueListDragging = false;
      row.classList.remove("dragging");
      if (moved) commit(orderFromDom());
      if (settingsRefreshDeferred) refreshSettingsUI();
    };
    drag.addEventListener("pointerup", end);
    drag.addEventListener("pointercancel", end);
    return drag;
  };
  for (const entry of entries) {
    const option = options.find((o) => o.value === entry.id);
    const label = option ? option.label : entry.id;
    const row = element("div", "vl-row");
    row.dataset.value = entry.id;
    row.dataset.label = label;
    const minus = element("button", "vl-dot minus", "−");
    minus.type = "button";
    minus.setAttribute("aria-label", `Hide ${label}`);
    minus.addEventListener("click", () =>
      commit(entries.filter((e) => e.id !== entry.id)),
    );
    row.appendChild(minus);
    row.appendChild(element("span", "vl-name", label));
    if (big) {
      const bigButton = element(
        "button",
        "vl-big" + (entry.big ? " selected" : ""),
        entry.big ? "Big" : "Normal",
      );
      bigButton.type = "button";
      bigButton.addEventListener("click", () =>
        commit(
          entries.map((e) =>
            e.id === entry.id ? { id: e.id, big: !e.big } : e,
          ),
        ),
      );
      row.appendChild(bigButton);
    }
    row.appendChild(handle(row));
    shown.appendChild(row);
  }
  const rest = options.filter((option) => !byId.has(option.value));
  for (const option of rest) {
    const row = element("div", "vl-row");
    row.dataset.value = option.value;
    row.dataset.label = option.label;
    const plus = element("button", "vl-dot plus", "+");
    plus.type = "button";
    plus.setAttribute("aria-label", `Show ${option.label}`);
    plus.addEventListener("click", () =>
      commit(entries.concat([{ id: option.value, big: false }])),
    );
    row.appendChild(plus);
    row.appendChild(element("span", "vl-name", option.label));
    hidden.appendChild(row);
  }
  // The mockup's shape: a heading, then the card of rows — one pair per
  // list, so Shown and Hidden each sit in their own inset card.
  const wrap = element("div", "value-editor");
  if (shown.childElementCount > 0) {
    wrap.appendChild(element("div", "set-head", "Shown"));
    const shownCard = element("div", "set-group");
    shownCard.appendChild(shown);
    wrap.appendChild(shownCard);
  }
  wrap.appendChild(element("div", "set-head", "Hidden"));
  const hiddenCard = element("div", "set-group");
  hiddenCard.appendChild(hidden);
  wrap.appendChild(hiddenCard);
  return wrap;
}

// This device's two lists, drawn into the templates the page moves in.
function renderDeviceDisplay() {
  const pick = deviceDisplay();
  const options = METRIC_FIELDS.map((f) => ({ value: f[4], label: f[0] }));
  const fill = (hostId, entries, big, onChange) => {
    const host = $(hostId);
    if (!host) return;
    clear(host);
    host.appendChild(valueListView(options, entries, big, onChange));
  };
  fill("device-display-lastshot", pick.lastShot, true, (next) => {
    const pickNow = deviceDisplay();
    pickNow.lastShot = next.map((entry) => ({
      id: entry.id,
      big: entry.big === true,
    }));
    saveDeviceDisplay(pickNow);
  });
  fill(
    "device-display-table",
    pick.table.map((id) => ({ id, big: false })),
    false,
    (next) => {
      const pickNow = deviceDisplay();
      pickNow.table = next.map((entry) => entry.id);
      saveDeviceDisplay(pickNow);
    },
  );
}

$("device-display-lastshot-reset").addEventListener("click", () => {
  const next = deviceDisplay();
  next.lastShot = deviceDisplayDefault().lastShot;
  saveDeviceDisplay(next);
});
$("device-display-table-reset").addEventListener("click", () => {
  const next = deviceDisplay();
  next.table = deviceDisplayDefault().table;
  saveDeviceDisplay(next);
});
// Built once at load and rebuilt after every change: the card is static,
// the choices live in this browser.
renderDeviceDisplay();
// The Auto rule reads the device's own preference live: a system change
// re-resolves the look without a reload.
if (window.matchMedia) {
  const contrastQuery = window.matchMedia("(prefers-contrast: more)");
  const onContrastChange = () => applyLook();
  if (contrastQuery.addEventListener) {
    contrastQuery.addEventListener("change", onContrastChange);
  } else if (contrastQuery.addListener) {
    contrastQuery.addListener(onContrastChange);
  }
}

// ── Home card levels: Full, Compact, Dots ───────────────────────────────────
//
// One button cycles the three levels of the Simulator, launch monitor and
// Putting cards; the pick lives in this browser alone (localStorage), like
// the device look and the automatic-video preference. Full is today's page.
// Compact keeps each card's name, pills and status bar and hides its
// buttons; Dots replaces the cards with one row of three coloured circles —
// the colour each section's status bar carries, with the status also in the
// accessible name, never colour alone. The popup shows one section's *real*
// card — the very elements the renderers update — so there is no second set
// of controls to keep in step, and the Test Shot's hidden-while-refused rule
// and the confirm dialog apply inside it exactly as on the page.

const CARD_LEVEL_KEY = "mlm2pro-card-level";
const CARD_LEVELS = ["full", "compact", "dots"];

const CARD_SECTIONS = {
  sim: {
    article: "sim-card",
    title: "sim-title",
    dot: "dot-sim",
    fullName: "Simulator",
    status: () => (state && state.simulator ? state.simulator.status || "NOT CONNECTED" : "NOT CONNECTED"),
  },
  monitor: {
    article: "monitor-card",
    title: "monitor-title",
    dot: "dot-monitor",
    fullName: "Launch monitor",
    status: () => (state && state.monitor ? state.monitor.status || "NOT CONNECTED" : "NOT CONNECTED"),
  },
  putting: {
    article: "putting-card",
    title: "putting-title",
    dot: "dot-putting",
    fullName: "Webcam Putting",
    // With the master on the dot carries the pill's state, Enabled in the ok
    // colour and Disabled in the idle grey. With it off it speaks the
    // snapshot's own status — the very words the banner shows — so a green
    // "Using launch monitor putting" dot never reads "Disabled"; the dot's
    // colour and the heading's accessible name both come from here.
    status: () => {
      const p = state && state.putting;
      if (!p) return "Disabled";
      if (p.master) return p.enabled ? "Enabled" : "Disabled";
      return p.status || "Disabled";
    },
  },
};

function cardLevel() {
  let level = null;
  try {
    level = localStorage.getItem(CARD_LEVEL_KEY);
  } catch {
    // Storage blocked: Full until the page closes.
  }
  return CARD_LEVELS.includes(level) ? level : "full";
}

function saveCardLevel(level) {
  try {
    localStorage.setItem(CARD_LEVEL_KEY, level);
  } catch {
    // The level applies until the page closes.
  }
}

function cardLevelName(level) {
  return level.charAt(0).toUpperCase() + level.slice(1);
}

let cardPopupSection = null; // the section key the popup shows, or null
let cardPopupPushed = false; // a history entry belongs to the open popup
let cardPopupClosing = false; // a UI close is under way (history.back())
let cardPopupOpener = null; // the control that opened the popup, for focus
const cardPopupAnchors = {}; // where each card lived, to put it back

function applyCardLevel() {
  const level = cardLevel();
  document.documentElement.dataset.cards = level;
  const button = $("card-level-button");
  const name = cardLevelName(level);
  $("card-level-label").textContent = name;
  button.setAttribute(
    "aria-label",
    `Home cards: ${name}. Activate to change the layout (Full, Compact, Dots).`,
  );
  button.title = `Home cards: ${name} — tap to change`;
  for (const key of Object.keys(CARD_SECTIONS)) refreshSectionTitle(key);
  // The cards' height moved: the recent list refits to the room that is left,
  // and the tiles restack or run one line for the room they now have.
  fitRecentList();
  fitMetricTiles();
}

// The card's name is a button only while it does something: Compact on the
// page opens that section's popup. A card inside the popup is not a button
// either — the popup already names the section. The heading keeps its id, so
// the card's accessible name always comes from it.
function refreshSectionTitle(key) {
  const section = CARD_SECTIONS[key];
  const title = $(section.title);
  const interactive = cardLevel() === "compact" && cardPopupSection !== key;
  if (interactive) {
    title.setAttribute("role", "button");
    title.setAttribute("tabindex", "0");
    // The status is in the name, so no one has to read the colour.
    title.setAttribute(
      "aria-label",
      `${section.fullName}: ${section.status()}. Open its controls.`,
    );
  } else {
    title.removeAttribute("role");
    title.removeAttribute("tabindex");
    title.removeAttribute("aria-label");
  }
}

// The dots' colour is the section's status-bar colour; the accessible name
// carries the same status in words.
function renderDots() {
  for (const [key, section] of Object.entries(CARD_SECTIONS)) {
    const dot = $(section.dot);
    const status = section.status();
    dot.setAttribute(
      "aria-label",
      `${section.fullName}: ${status}. Open its controls.`,
    );
    // The dot wears the bar's own tone, the one table both surfaces use.
    const cls = toneClass(
      key === "putting"
        ? state.putting.tone
        : key === "monitor"
          ? state.monitor.tone
          : state.simulator.tone,
    );
    dot.querySelector(".dot-circle").className = `dot-circle ${cls}`.trim();
  }
}

function openCardPopup(key, opener) {
  if (cardPopupSection === key) return;
  if (cardPopupSection) closeCardPopupNow(); // a switch: the old card goes back first
  const section = CARD_SECTIONS[key];
  const article = $(section.article);
  cardPopupAnchors[key] = { parent: article.parentNode, next: article.nextSibling };
  cardPopupOpener = opener || null;
  cardPopupSection = key;
  $("card-popup-host").appendChild(article);
  $("card-popup")
    .querySelector(".card-popup-card")
    .setAttribute("aria-labelledby", section.title);
  $("card-popup").hidden = false;
  for (const other of Object.keys(CARD_SECTIONS)) refreshSectionTitle(other);
  $("card-popup-x").focus();
  history.pushState({ mlm2proCardPopup: key }, "");
  cardPopupPushed = true;
}

// The direct close: the card goes back where it lived, the popup hides, the
// opener takes the focus. No history is touched here — callers that pushed
// an entry go through requestCloseCardPopup instead.
function closeCardPopupNow() {
  if (!cardPopupSection) return;
  const key = cardPopupSection;
  cardPopupSection = null;
  cardPopupPushed = false;
  const article = $(CARD_SECTIONS[key].article);
  const anchor = cardPopupAnchors[key];
  if (anchor && anchor.parent) anchor.parent.insertBefore(article, anchor.next);
  delete cardPopupAnchors[key];
  $("card-popup").hidden = true;
  for (const other of Object.keys(CARD_SECTIONS)) refreshSectionTitle(other);
  const opener = cardPopupOpener;
  cardPopupOpener = null;
  if (opener && opener.offsetParent !== null) opener.focus();
}

// The close a user asks for (X, outside tap, Escape, a level change, a
// disconnect): the entry the popup pushed goes with it, so Back never turns
// into a dead step or a way off the page.
function requestCloseCardPopup() {
  if (!cardPopupSection || cardPopupClosing) return;
  cardPopupClosing = true;
  const key = cardPopupSection;
  if (cardPopupPushed) {
    history.back(); // the popstate handler below does the close
    setTimeout(() => {
      // If the browser never pops an entry (it does here), close anyway —
      // but only this popup: a newer one may already be open.
      if (cardPopupSection === key) closeCardPopupNow();
      cardPopupClosing = false;
    }, 400);
  } else {
    closeCardPopupNow();
    cardPopupClosing = false;
  }
}

// The browser's Back button (or its gesture): close the popup, never leave
// the page — the entry it pops is the one the popup pushed.
window.addEventListener("popstate", () => {
  if (cardPopupSection) closeCardPopupNow();
  cardPopupClosing = false;
});

$("card-level-button").addEventListener("click", () => {
  const next = CARD_LEVELS[(CARD_LEVELS.indexOf(cardLevel()) + 1) % CARD_LEVELS.length];
  saveCardLevel(next);
  if (cardPopupSection) requestCloseCardPopup();
  applyCardLevel();
});

for (const [key, section] of Object.entries(CARD_SECTIONS)) {
  $(section.dot).addEventListener("click", () => openCardPopup(key, $(section.dot)));
  const title = $(section.title);
  const openIfCompact = () => {
    if (cardLevel() === "compact" && !cardPopupSection) openCardPopup(key, title);
  };
  title.addEventListener("click", openIfCompact);
  title.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" && event.key !== " ") return;
    event.preventDefault();
    openIfCompact();
  });
}

$("card-popup-x").addEventListener("click", requestCloseCardPopup);
$("card-popup").addEventListener("click", (event) => {
  if (event.target === $("card-popup")) requestCloseCardPopup();
});
$("card-popup").addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    requestCloseCardPopup();
    return;
  }
  if (event.key !== "Tab") return;
  // Dialog basics: while the popup is open, focus circles inside it.
  const card = $("card-popup").querySelector(".card-popup-card");
  const focusables = [...card.querySelectorAll("button, input, select, textarea, [href]")]
    .filter((el) => !el.disabled && el.offsetParent !== null);
  if (focusables.length === 0) return;
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  if (event.shiftKey && document.activeElement === first) {
    event.preventDefault();
    last.focus();
  } else if (!event.shiftKey && document.activeElement === last) {
    event.preventDefault();
    first.focus();
  }
});

// The newest shot this page has not seen before. Only shots that arrive
// while the page is open and watching can open a video: on load and after a
// reconnect the current shot is already known, and a hidden page queues
// nothing.
let knownShotIds = null;
let pendingAutoShot = null;

document.addEventListener("visibilitychange", () => {
  if (document.hidden) pendingAutoShot = null;
});

function autoVideoTick() {
  if (!state || !state.shots) return;
  if (knownShotIds === null) {
    knownShotIds = new Set(state.shots.map((shot) => shot.id));
    pendingAutoShot = null;
    return;
  }
  const latest = state.last_shot || state.shots[0];
  if (latest && !knownShotIds.has(latest.id)) {
    knownShotIds.add(latest.id);
    // A newer shot replaces whatever was waiting.
    pendingAutoShot = autoVideoSettings().on && !document.hidden ? latest.id : null;
  }
  const saved = autoVideoSettings();
  if (!saved.on || document.hidden) {
    pendingAutoShot = null;
    return;
  }
  if (!pendingAutoShot) return;
  const shot = shotById(pendingAutoShot);
  if (!shot) return;
  const want = saved.angle === "0" ? [1, 2] : [Number(saved.angle)];
  const ready = want.every((angle) =>
    shot.videos.some((video) => video.angle === angle && video.status === "ready"),
  );
  if (!ready) return;
  pendingAutoShot = null;
  openVideoAuto(shot, want);
}

// Opens the clips the setting asked for: one, or both side by side when the
// window is wide. Muted and playsinline like every video on the page; if the
// browser refuses to start them, the Play button is right there.
async function openVideoAuto(shot, want, allowHevc = true) {
  if (want.length === 2 && window.innerWidth >= 700) {
    const my = ++videoRequest;
    resetVideoGestures(); // a (re)open starts clean: no picture left painted.
    videoShot = shot;
    videoAngle = 1;
    videoLabel = "Shot Vision + Impact Vision";
    videoPaired = true;
    videoUsedHevc = false;
    hevcFellBack = false;
    $("video-modal").hidden = false;
    // The pair keeps its side-by-side row even on a short landscape window.
    $("video-modal").classList.add("paired");
    $("video-title").textContent = "Shot Vision + Impact Vision";
    $("video-pair").hidden = false;
    const pair = [$("video"), $("video-b")];
    pair[1].hidden = false;
    showBar(true);
    // The angle row is part of the window in both views: in the pair it lets
    // the user drop back to one angle.
    renderAngleButtons();
    const hevc = allowHevc && hevcCapable();
    // Each clip probes and retries on its own: a clip that needs a real
    // conversion never holds back the other, and one that is ready starts
    // at once. A preparing clip is retried quickly first, then every 2 s —
    // the same rhythm as the single view.
    const prepAttempts = { 1: 0, 2: 0 };
    let pairReady = 0;
    const setClip = async (index, angle) => {
      const probe = await probeVideo(shot, angle, false, hevc);
      if (my !== videoRequest) return;
      if (probe.ok) {
        pair[index].src = probe.url;
        if (probe.codec === "hvc1") {
          videoUsedHevc = true;
          startHevcWatchdog();
        }
        pair[index].play().catch(() => {});
        pairReady += 1;
        if (pairReady === 2) setMessage($("video-message"), "");
      } else if (probe.preparing) {
        const attempt = prepAttempts[angle]++;
        setMessage($("video-message"), "That video is still being prepared.");
        setTimeout(() => {
          if (my === videoRequest && !$("video-modal").hidden) setClip(index, angle);
        }, attempt === 0 ? 500 : 2000);
      } else {
        setMessage($("video-message"), probe.message);
      }
    };
    await Promise.all([setClip(0, 1), setClip(1, 2)]);
    trackVideo();
    return;
  }
  // One clip, or both on a narrow window: the first one asked for.
  const angle = want[0] === 2 && !shot.videos.some((v) => v.angle === 1 && v.status === "ready") ? 2 : 1;
  openVideo(shot, angle, angle === 2 ? "Impact Vision" : "Shot Vision", false, allowHevc);
}

// "Close after playing" ends the modal when the clip ends; with the setting
// off the loop keeps going, like a manual open.
$("video").addEventListener("ended", () => {
  if (autoVideoSettings().close && !$("video-modal").hidden) closeVideo();
});

function render() {
  if (!state) return;
  applyLook();
  renderDeviceLook();
  renderSimulator();
  renderMonitor();
  renderPutting();
  renderDots();
  // The Compact titles carry the live status in their accessible name.
  for (const key of Object.keys(CARD_SECTIONS)) refreshSectionTitle(key);
  renderLastShot();
  renderShots();
  renderRemote();
  refreshSettingsUI();
  renderUpdate();
  applyEnabled();
  autoVideoTick();
}

// ── App update (K1, K5) ─────────────────────────────────────────────────────

// What the page is waiting on from the computer: the tag it asked for, the
// version that was running before, when the trigger went out and the last
// installer state seen, for the "did not finish" reason.
const UPDATE_KEY = "mlm2pro-update-pending";

function updatePending() {
  try {
    const raw = JSON.parse(localStorage.getItem(UPDATE_KEY) || "null");
    return raw && raw.tag ? raw : null;
  } catch {
    return null;
  }
}

function saveUpdatePending(next) {
  localStorage.setItem(UPDATE_KEY, JSON.stringify(next));
}

function clearUpdatePending() {
  localStorage.removeItem(UPDATE_KEY);
}

const UPDATE_BUSY_STATES = ["checking", "downloading", "verifying", "installing", "restarting"];

function renderUpdate() {
  const body = $("update-body");
  const message = $("update-message");
  const update = state.update;
  clear(body);
  if (update.state === "https-only") {
    const hint = element("p", "note", "Open this page over HTTPS to update.");
    body.appendChild(hint);
    // The same handoff the secure settings rows offer: continue to the
    // secure page, signed in, where updating works.
    if (httpsHandoffAvailable()) {
      body.appendChild(handoffRow("Continue over HTTPS to update", true));
    }
    updateOverlay(false, "");
    return;
  }
  const installed = element("p", "setting-row");
  installed.appendChild(
    element("span", "", `Installed: ${update.installed}`),
  );
  body.appendChild(installed);

  // An empty channel is not "up to date": the page says what the channel
  // holds, the way the desktop's About does.
  if (!update.available && update.outcome === "no-release") {
    body.appendChild(element("p", "note", "No stable release yet."));
  }

  const busy = UPDATE_BUSY_STATES.includes(update.state);
  if (update.available) {
    const offer = element("p", "setting-row");
    const tag = element("span", "", `Update available: ${update.available.tag}`);
    offer.appendChild(tag);
    if (update.available.prerelease) {
      offer.appendChild(element("span", "pill on", "Preview"));
    }
    body.appendChild(offer);
    if (update.available.notes) {
      // Plain text, never HTML: the notes are the release's own text.
      const notes = element("div", "update-notes");
      notes.textContent = update.available.notes;
      body.appendChild(notes);
    }
  }

  const buttons = element("div", "button-row");
  const check = element("button", "button", "Check for updates");
  check.type = "button";
  check.disabled = busy;
  check.addEventListener("click", () => action({ action: "updateCheck" }));
  buttons.appendChild(check);
  if (update.available && update.can_install) {
    const install = element(
      "button",
      "button selected",
      `Update and restart ${update.available.tag}`,
    );
    install.type = "button";
    install.disabled = busy;
    install.addEventListener("click", () => confirmUpdate(update.available.tag));
    buttons.appendChild(install);
  } else if (update.available) {
    const note = element(
      "p",
      "note",
      "This installation cannot replace itself; download the new version on the computer.",
    );
    body.appendChild(note);
  }
  body.appendChild(buttons);

  if (!busy && update.state !== "idle" && update.state !== "error") {
    message.textContent = "";
  }
  if (update.state === "error") {
    message.textContent = update.state;
  }

  // The full-screen progress (K5) while the computer installs; the page
  // itself stays connected until the computer closes for the restart.
  if (update.state === "downloading") {
    const total = update.progress?.total;
    const done = update.progress?.downloaded ?? 0;
    const text = total
      ? `Downloading ${Math.min(100, Math.round((done / total) * 100))}%`
      : "Downloading…";
    updateOverlay(true, text, total ? done / total : null);
  } else if (update.state === "checking") {
    updateOverlay(true, "Checking for updates…", null);
  } else if (["verifying", "installing", "restarting"].includes(update.state)) {
    const words = {
      verifying: "Verifying the download…",
      installing: "Installing…",
      restarting: "Restarting…",
    };
    updateOverlay(true, words[update.state], null);
  } else {
    updateOverlay(false, "");
  }

  // After the restart: did the computer come back on the new version?
  const pending = updatePending();
  if (pending && busy && update.state !== pending.lastState) {
    // Keep the last installer state, so a "did not finish" can say why.
    pending.lastState = update.state;
    saveUpdatePending(pending);
  }
  if (pending) {
    if (update.installed !== pending.installedBefore) {
      // The computer is back; on the new tag it is a success, on anything
      // else the install did not finish and this is the reason.
      const reached = update.installed === pending.tag;
      clearUpdatePending();
      updateOverlay(false, "");
      message.textContent = reached
        ? `Updated to ${update.installed}.`
        : `The update did not finish: still on ${update.installed}.${
            pending.lastState && pending.lastState !== "idle"
              ? ` ${pending.lastState}`
              : ""
          }`;
      return;
    }
    if (!eventsOpen && Date.now() - pending.startedAt > 3 * 60 * 1000) {
      updateOverlay(
        true,
        "The app has not come back. Check the computer.",
        null,
      );
      return;
    }
  }
}

function updateOverlay(show, text, fraction) {
  const overlay = $("update-overlay");
  overlay.hidden = !show;
  if (!show) return;
  $("update-overlay-state").textContent = text;
  const fill = $("update-bar-fill");
  if (fraction === null || fraction === undefined) {
    fill.style.width = "100%";
    fill.classList.add("indeterminate");
  } else {
    fill.classList.remove("indeterminate");
    fill.style.width = `${Math.round(fraction * 100)}%`;
  }
}

function confirmUpdate(tag) {
  pendingConfirm = () => {
    const before = state.update.installed;
    saveUpdatePending({
      tag,
      installedBefore: before,
      startedAt: Date.now(),
      lastState: state.update.state,
    });
    action({ action: "updateInstall", version: tag });
  };
  $("confirm-text").textContent =
    `Update and restart to ${tag}? The app closes, installs and restarts. ` +
    "Any text you are typing on the computer is discarded.";
  $("confirm-dialog").hidden = false;
  $("confirm-ok").focus();
}

// The Home page's putting card, as the desktop's: the state its buttons act
// on, and the Auto Close label the desktop's button carries. The Auto Close
// button is a plain button like its neighbours — the state lives in its
// text, in both places.
function renderPutting() {
  const putting = state.putting;
  const pill = $("putting-pill");
  // Master switch off: "Off" and nothing else.
  pill.textContent = !putting.master ? "Off" : putting.enabled ? "Enabled" : "Disabled";
  pill.className = `pill ${putting.master && putting.enabled ? "on" : ""}`;
  // The putting bar's own words and colour, the same the desktop banner
  // shows; nothing said yet leaves the banner hidden, as before.
  const banner = $("putting-banner");
  banner.textContent = putting.status || "";
  banner.hidden = !putting.status;
  banner.className = `status-banner ${toneClass(putting.tone)}`;
  $("putting-autoclose").textContent = putting.auto_close
    ? "Auto Close: On"
    : "Auto Close: Off";
}

// ── Video (item 5) ─────────────────────────────────────────────────────────

async function probeVideo(shot, angle, retry, hevc) {
  const parts = [];
  if (retry) parts.push("retry=1");
  // The page says only which of the two copies it would like; the server
  // decides what the source can be and says so in the response header.
  if (hevc) parts.push("hevc=1");
  const url = `/api/video/${encodeURIComponent(shot.id)}/${angle}`
    + (parts.length ? `?${parts.join("&")}` : "");
  const response = await fetch(url, {
    credentials: "same-origin",
    headers: { Range: "bytes=0-0" },
  });
  if (response.status === 503) return { ok: false, preparing: true };
  if (response.status === 422) {
    const body = await response.json().catch(() => ({}));
    const message = body.error || "That video cannot be played.";
    return { ok: false, message, retryable: /took too long/.test(message) };
  }
  if (response.status === 404) return { ok: false, message: "That video is not available." };
  if (!response.ok && response.status !== 206) return { ok: false, message: "That video is not available." };
  return { ok: true, url, codec: response.headers.get("x-mlm2pro-codec") };
}

// ── HEVC: devices that can play it take the recording as it was saved ──────
//
// A capable device asks for the HEVC copy (the server remuxes with the hvc1
// tag, never re-encodes); everyone else gets the H.264 copy as before. A
// device that claims HEVC and then fails to play it falls back once, on the
// H.264 copy, and the memory of the failure lives in this browser only.
const HEVC_FAIL_KEY = "mlm2pro-hevc-failed";

function hevcCapable() {
  try {
    if (localStorage.getItem(HEVC_FAIL_KEY) === "1") return false;
  } catch {
    return false;
  }
  const probe = document.createElement("video");
  return probe.canPlayType('video/mp4; codecs="hvc1"') !== ""
    || probe.canPlayType('video/mp4; codecs="hev1"') !== "";
}

let videoUsedHevc = false;
let videoPaired = false;
let videoLabel = "";
let hevcWatchdog = 0;
let hevcFellBack = false;

function startHevcWatchdog() {
  if (hevcWatchdog) clearTimeout(hevcWatchdog);
  hevcWatchdog = 0;
  if (!videoUsedHevc) return;
  // A claim of HEVC that shows no frame is a failure like any other.
  const stuck = (video) => video.videoWidth === 0 || video.readyState < 2;
  hevcWatchdog = setTimeout(() => {
    hevcWatchdog = 0;
    // In the pair BOTH clips must show a frame: a stuck picture in either
    // one is a failure like any other, and the fallback re-opens the pair
    // on the copy every browser can play. The second clip is only judged
    // once it actually has a src — one still preparing has its own retries
    // and must not trigger the fallback.
    const second = $("video-b");
    const secondStuck =
      videoPaired && !second.hidden && second.hasAttribute("src") && stuck(second);
    if (stuck($("video")) || secondStuck) hevcFallback();
  }, 4000);
}

function hevcFallback() {
  if (!videoUsedHevc || hevcFellBack) return;
  hevcFellBack = true;
  if (hevcWatchdog) {
    clearTimeout(hevcWatchdog);
    hevcWatchdog = 0;
  }
  try {
    localStorage.setItem(HEVC_FAIL_KEY, "1");
  } catch {
    // A full store must not keep the video playable.
  }
  // One automatic re-open on the copy every browser can play.
  if (videoPaired) {
    openVideoAuto(videoShot, [1, 2], false);
  } else {
    openVideo(videoShot, videoAngle, videoLabel, false, false);
  }
}

async function openVideo(shot, angle, label, retry, allowHevc = true, prepAttempt = 0) {
  const my = ++videoRequest; // a newer open supersedes this one (quick changes).
  resetVideoGestures(); // a (re)open starts clean: no picture left painted.
  videoShot = shot;
  videoAngle = angle;
  videoLabel = label;
  videoPaired = false;
  videoUsedHevc = false;
  hevcFellBack = false;
  videoRetryOffered = false;
  // A single open always shows one video: the pair is cleared here, so a
  // manual open after an automatic both-view never leaves two clips up.
  $("video-pair").hidden = false;
  $("video-b").hidden = true;
  $("video-modal").hidden = false;
  $("video-modal").classList.remove("paired");
  $("video-title").textContent = label;
  showBar(true);
  setMessage($("video-message"), "Starting video…");
  const oldRetry = $("video-message").parentNode.querySelector(".retry-button");
  if (oldRetry) oldRetry.remove();
  const probe = await probeVideo(shot, angle, retry, allowHevc && hevcCapable());
  if (my !== videoRequest) return;
  if (!probe.ok) {
    $("video").removeAttribute("src");
    if (probe.preparing) {
      setMessage($("video-message"), "That video is still being prepared.");
      // The first retry comes quickly — the first request may have given up
      // on a remux still running — and after that, back off to every 2 s.
      const delay = prepAttempt === 0 ? 500 : 2000;
      setTimeout(() => {
        if (my === videoRequest && !$("video-modal").hidden)
          openVideo(shot, angle, label, false, allowHevc, prepAttempt + 1);
      }, delay);
    } else {
      setMessage($("video-message"), probe.message);
      // One manual "Try again" after a time-limit failure (item 2).
      if (probe.retryable && !videoRetryOffered) {
        videoRetryOffered = true;
        const again = element("button", "button retry-button", "Try again");
        again.type = "button";
        again.addEventListener("click", () => openVideo(shot, angle, label, true));
        $("video-message").after(again);
      }
    }
    return;
  }
  const video = $("video");
  video.src = probe.url;
  videoUsedHevc = probe.codec === "hvc1";
  startHevcWatchdog();
  video.loop = $("video-loop").classList.contains("selected");
  const speedButton = document.querySelector(".speed.selected");
  video.playbackRate = speedButton ? Number(speedButton.dataset.speed) || 1 : 1;
  setMessage($("video-message"), "");
  video.play().catch(() => {});
  renderAngleButtons();
  trackVideo();
}

function renderAngleButtons() {
  const row = $("video-angles");
  clear(row);
  if (!videoShot) return;
  for (const video of videoShot.videos) {
    // The name with a small "no video" beside it while the clip is not
    // ready, on one line, like the Home row's buttons.
    const button = element("button", "button video-btn");
    button.type = "button";
    button.appendChild(document.createTextNode(video.label));
    const unavailable = video.status !== "ready" || !live;
    button.disabled = unavailable;
    if (unavailable) button.appendChild(element("small", "no-video", "no video"));
    if (video.angle === videoAngle) button.classList.add("selected");
    button.addEventListener("click", () => openVideo(videoShot, video.angle, video.label, false));
    row.appendChild(button);
  }
}

function clipFps() {
  // The clip being shown has its own frame rate — the Impact Vision clip
  // is not the swing clip's, and the frame numbers follow the picture.
  // Explicit check instead of an optional chain: a missing clip keeps the
  // default frame rate instead of depending on syntax older browsers lack.
  const video = videoShot
    ? videoShot.videos.find((v) => v.angle === videoAngle)
    : null;
  const own = video && video.fps > 0 ? video.fps : 0;
  const shotFps = videoShot ? videoShot.clip_fps : 0;
  const fps = own > 0 ? own : shotFps;
  return Math.max(1, fps > 0 ? fps : 15);
}

// The filled part of the scrubber: a CSS variable the track gradient reads,
// kept in step with the slider so the played part is never a guess.
function setScrubFill() {
  const slider = $("video-frame");
  const max = Number(slider.max) || 0;
  const value = Number(slider.value) || 0;
  const pct = max > 0 ? (value / max) * 100 : 0;
  slider.style.setProperty("--fill", `${pct}%`);
}

// The playable length of the clip in seconds: the media's own duration,
// cut to what the browser can actually seek to. 0 while unknown.
function playableEnd(video) {
  let end = Number.isFinite(video.duration) ? video.duration : 0;
  const seekable = video.seekable;
  if (seekable && seekable.length > 0) {
    const last = seekable.end(seekable.length - 1);
    if (Number.isFinite(last) && last > 0 && last < end) end = last;
  }
  return end > 0 ? end : 0;
}

// The slider spans 0..frames, and that is mapped onto the real playable
// time, so a frame rate in the metadata that differs from the file's can
// never aim a seek past the end (the old fps*time maths did, and the
// picture jumped about over the last third of the bar).
function scrubFrames(end, fps) {
  return Math.max(0, Math.round(end * fps) - 1);
}
function frameSeconds(frame, frames, end) {
  if (!(end > 0)) return 0;
  const f = Math.min(Math.max(0, frame), frames);
  // Middle of the frame, not its start; never past the last playable instant.
  return Math.min((f + 0.5) / (frames + 1) * end, Math.max(0, end - 0.001));
}
function secondsFrame(time, frames, end) {
  if (!(end > 0)) return 0;
  const f = Math.floor(time / end * (frames + 1));
  return Math.min(frames, Math.max(0, f));
}

function pauseVideo() {
  const video = $("video");
  if (video) video.pause();
  if (videoFrameRequest) cancelAnimationFrame(videoFrameRequest);
  videoFrameRequest = 0;
}

function closeVideo() {
  pauseVideo();
  if (hevcWatchdog) {
    clearTimeout(hevcWatchdog);
    hevcWatchdog = 0;
  }
  videoRequest++;
  if (barTimer) clearTimeout(barTimer);
  barTimer = 0;
  // A swipe mid-flight ends with the window: the picture goes home with it
  // and the next open starts clean.
  swipePointerId = null;
  swipeEngaged = false;
  clearSwipePaint();
  if (videoFlashTimer) {
    clearTimeout(videoFlashTimer);
    videoFlashTimer = 0;
  }
  const flash = $("video-flash");
  flash.hidden = true;
  flash.classList.remove("show", "flash-play", "flash-pause");
  const video = $("video");
  video.pause();
  video.removeAttribute("src");
  video.load();
  $("video-modal").hidden = true;
  videoShot = null;
  const oldRetry = $("video-message").parentNode.querySelector(".retry-button");
  if (oldRetry) oldRetry.remove();
}

function trackVideo() {
  if (videoFrameRequest) cancelAnimationFrame(videoFrameRequest);
  const video = $("video");
  const slider = $("video-frame");
  const step = () => {
    if ($("video-modal").hidden) return;
    const end = playableEnd(video);
    const frames = scrubFrames(end, clipFps());
    slider.max = String(frames);
    if (document.activeElement !== slider) {
      // Floor: seeking to the middle of frame n must not read as n+1.
      const frame = secondsFrame(video.currentTime, frames, end);
      slider.value = String(frame);
      $("video-frame-number").textContent = String(frame);
    }
    setScrubFill();
    const play = $("video-play");
    play.classList.toggle("playing", !video.paused);
    play.setAttribute("aria-label", video.paused ? "Play" : "Pause");
    if (!video.paused) videoFrameRequest = requestAnimationFrame(step);
    else videoFrameRequest = 0;
  };
  step();
}

// ── Wiring ─────────────────────────────────────────────────────────────────

$("pair-button").addEventListener("click", pair);
$("pair-code").addEventListener("keydown", (e) => { if (e.key === "Enter") pair(); });
// Digits only, spaces ignored: a hand-typed code never carries garbage, and
// the field stays eight big digits on the numeric keypad.
$("pair-code").addEventListener("input", () => {
  const el = $("pair-code");
  const digits = el.value.replace(/[^0-9]/g, "").slice(0, 8);
  if (el.value !== digits) el.value = digits;
});
// A changed fragment in the same tab (a fresh QR scan) pairs again without a
// reload; the code the page spent is gone from the address, so a new one
// always arrives as a new hash.
window.addEventListener("hashchange", async () => {
  const match = /^#(\d{1,8})$/.exec(location.hash);
  if (!match) return;
  $("pair-code").value = match[1];
  await pair();
});
for (const [id, act] of [
  ["sim-connect", "simulatorConnect"],
  ["sim-cancel", "simulatorCancel"],
  ["sim-disconnect", "simulatorDisconnect"],
  ["sim-start", "startSimulator"],
  ["sim-test", "testShot"],
  ["monitor-connect", "monitorConnect"],
  ["monitor-disconnect", "monitorDisconnect"],
  ["monitor-arm", "monitorArm"],
  ["monitor-disarm", "monitorDisarm"],
  ["putting-connect", "puttingConnect"],
  ["putting-disconnect", "puttingDisconnect"],
  ["putting-autoclose", "puttingAutoClose"],
]) {
  $(id).addEventListener("click", () => action({ action: act }));
}
for (const tab of ["home", "shots", "remote", "settings"]) {
  $(`tab-${tab}`).addEventListener("click", () => showPage(tab));
}
$("video-close").addEventListener("click", closeVideo);

// ── Scroll lock: a full-viewport layer must not leave the page's own
// scrollbar drawn over it. The last layer to close hands the scrollbar back.
const SCROLL_LOCK_IDS = ["video-modal", "card-popup", "confirm-dialog", "update-overlay"];
function syncScrollLock() {
  const open = SCROLL_LOCK_IDS.some((id) => !$(id).hidden);
  document.documentElement.classList.toggle("page-locked", open);
}
for (const id of SCROLL_LOCK_IDS) {
  new MutationObserver(syncScrollLock)
    .observe($(id), { attributes: true, attributeFilter: ["hidden"] });
}
syncScrollLock();

// ── Short landscape: the bar overlays the picture. It hides after 3 s
// without touch, comes back on tap, and stays while the video is paused. ──
let barTimer = 0;
const barOverlay = () => window.matchMedia("(max-height: 500px)").matches;
function showBar(reset) {
  const bar = $("video-bottom");
  bar.classList.remove("bar-hidden");
  if (barTimer) clearTimeout(barTimer);
  barTimer = 0;
  if (reset && barOverlay()) {
    barTimer = setTimeout(() => {
      barTimer = 0;
      if (!$("video").paused) $("video-bottom").classList.add("bar-hidden");
    }, 3000);
  }
}
// ── The picture's own gestures ─────────────────────────────────────────────
// A tap on the video toggles play/pause — the same path as the round button,
// so the icons, the aria-label and the pair stay in step — brings the
// short-landscape bar back and flashes the new state in the middle. A swipe
// down closes the window like its ✕ does: the picture follows the finger and
// fades, springs home when released short, and closes past ~90 px or on a
// quick flick. Vertical intent only; one pointer at a time (a second finger
// is a pinch and cancels); the scrub bar, its buttons and pills, the ✕ and
// the message keep their own touch. The page behind never scrolls and
// Safari's pull-to-refresh never starts: the card carries touch-action none
// and the scroll lock carries overscroll-behavior none.

const SWIPE_SLOP_PX = 8;         // movement before a touch counts as a drag
const SWIPE_CLOSE_PX = 90;       // dragged this far down: the window closes
const SWIPE_FLICK_PX_MS = 0.45;  // downward speed that closes on its own
const SWIPE_FLICK_MIN_PX = 24;   // a flick still needs some distance
const SWIPE_FADE_PX = 190;       // the picture fades out over this drag

let swipePointerId = null;       // the one pointer steering the gesture
let swipeStartX = 0;
let swipeStartY = 0;
let swipeStartMs = 0;
let swipeDy = 0;                 // how far the picture follows the finger
let swipeEngaged = false;        // vertical intent confirmed
let swipeMoved = false;          // past the slop: the release is no longer a tap
let videoFlashTimer = 0;

// The elements that follow the finger: the visible picture(s) and the title.
function swipePicture() {
  const pictures = [$("video")];
  if (!$("video-b").hidden) pictures.push($("video-b"));
  pictures.push($("video-title"));
  return pictures;
}

function paintSwipe(dy) {
  const opacity = Math.max(0, 1 - dy / SWIPE_FADE_PX);
  const transform = `translateY(${Math.round(dy)}px)`;
  for (const picture of swipePicture()) {
    picture.style.transform = transform;
    picture.style.opacity = String(opacity);
  }
}

function clearSwipePaint() {
  for (const picture of [$("video"), $("video-b"), $("video-title")]) {
    picture.style.transform = "";
    picture.style.opacity = "";
    picture.classList.remove("swipe-spring");
  }
}

// The spring home when a swipe is released short: the transition class
// carries the return and the inline styles go once the picture is home.
function springSwipeBack() {
  if (swipeDy <= 0) {
    clearSwipePaint();
    return;
  }
  for (const picture of swipePicture()) picture.classList.add("swipe-spring");
  requestAnimationFrame(() => {
    requestAnimationFrame(() => {
      for (const picture of swipePicture()) {
        picture.style.transform = "translateY(0px)";
        picture.style.opacity = "1";
      }
    });
  });
  setTimeout(clearSwipePaint, 380);
}

function cancelSwipeGesture() {
  if (swipePointerId === null) return;
  const engaged = swipeEngaged;
  const dy = swipeDy;
  swipePointerId = null;
  swipeEngaged = false;
  swipeDy = 0;
  if (engaged && dy > 0) springSwipeBack();
  else clearSwipePaint();
}

// A (re)open or a close starts clean: no pointer mid-gesture, no paint left.
function resetVideoGestures() {
  swipePointerId = null;
  swipeEngaged = false;
  swipeDy = 0;
  clearSwipePaint();
}

function swipeCanStart(target) {
  // The picture, its title and the black around them start a swipe; the
  // scrub bar, its buttons and pills and the ✕ keep their own touch.
  if (!(target instanceof Element)) return false;
  if (target.closest("#video-bottom")) return false;
  if (target.closest("button")) return false;
  if (target.closest("input")) return false;
  return true;
}

$("video-modal").addEventListener("pointerdown", (event) => {
  if ($("video-modal").hidden) return;
  // Every new pointer press starts as a tap candidate. Reset before any early
  // return, so a drag left over from an earlier gesture can never eat a fresh
  // tap (and a pinch, which fires no click, is unaffected).
  swipeMoved = false;
  if (swipePointerId !== null) {
    // A second finger lands: a pinch, not a swipe. Drop the gesture.
    cancelSwipeGesture();
    return;
  }
  if (!event.isPrimary) return;
  if (event.pointerType === "mouse" && event.button !== 0) return;
  if (!swipeCanStart(event.target)) return;
  swipePointerId = event.pointerId;
  swipeStartX = event.clientX;
  swipeStartY = event.clientY;
  swipeStartMs = performance.now();
  swipeDy = 0;
  swipeEngaged = false;
  swipeMoved = false;
});

$("video-modal").addEventListener("pointermove", (event) => {
  if (event.pointerId !== swipePointerId) return;
  const dx = event.clientX - swipeStartX;
  const dy = event.clientY - swipeStartY;
  if (!swipeEngaged) {
    if (!swipeMoved) {
      if (Math.abs(dx) <= SWIPE_SLOP_PX && Math.abs(dy) <= SWIPE_SLOP_PX) return;
      swipeMoved = true;
    }
    // Vertical intent only: clearly downward and more vertical than
    // horizontal. Horizontal or upward does nothing at all.
    if (dy > 0 && dy > Math.abs(dx)) {
      swipeEngaged = true;
    } else {
      return;
    }
  }
  swipeDy = Math.max(0, dy);
  paintSwipe(swipeDy);
});

$("video-modal").addEventListener("pointerup", (event) => {
  if (event.pointerId !== swipePointerId) return;
  const dy = event.clientY - swipeStartY;
  const elapsed = Math.max(1, performance.now() - swipeStartMs);
  const engaged = swipeEngaged;
  swipePointerId = null;
  swipeEngaged = false;
  if (!engaged) return; // a tap or a sideways drag: the click path decides
  if (dy >= SWIPE_CLOSE_PX
      || (dy / elapsed >= SWIPE_FLICK_PX_MS && dy >= SWIPE_FLICK_MIN_PX)) {
    closeVideo(); // the same path as the ✕: pause, release, scroll lock
  } else {
    springSwipeBack();
  }
});

$("video-modal").addEventListener("pointercancel", (event) => {
  if (event.pointerId === swipePointerId) cancelSwipeGesture();
});

// One play/pause path for the round button and a tap on the picture alike:
// the pair never splits — when any clip is paused they all start, otherwise
// they all pause — and the button's icons and name follow through trackVideo.
// Returns the new state: playing when it returns true.
function toggleVideoPlayback() {
  const videos = [$("video")];
  if (videoPaired && !$("video-b").hidden) videos.push($("video-b"));
  const start = videos.some((video) => video.paused);
  for (const video of videos) {
    if (start) video.play().catch(() => {});
    else video.pause();
  }
  trackVideo();
  return start;
}

// The brief icon flash in the middle of the picture: the class comes off,
// the browser flushes, and the animation runs from the top again.
function flashPlayState(playing) {
  const flash = $("video-flash");
  if (videoFlashTimer) clearTimeout(videoFlashTimer);
  flash.classList.remove("show", "flash-play", "flash-pause");
  flash.hidden = false;
  void flash.offsetWidth;
  flash.classList.add("show", playing ? "flash-play" : "flash-pause");
  videoFlashTimer = setTimeout(() => {
    videoFlashTimer = 0;
    flash.hidden = true;
    flash.classList.remove("show", "flash-play", "flash-pause");
  }, 640);
}

// A tap on the picture: play/pause like the round button, the bar back (the
// short-landscape overlay hides over the picture), and the flash. A drag is
// not a tap: the pointer path above marks any movement past the slop, and
// the click that may follow is ignored.
function videoTapped() {
  if ($("video-modal").hidden) return;
  if (swipeMoved) return;
  showBar(true);
  flashPlayState(toggleVideoPlayback());
}

$("video").addEventListener("click", videoTapped);
$("video-b").addEventListener("click", videoTapped);
$("video-bottom").addEventListener("pointerdown", () => showBar(true));
$("video").addEventListener("play", () => showBar(true));
$("video").addEventListener("pause", () => showBar(false));
$("video-play").addEventListener("click", () => {
  toggleVideoPlayback();
});
$("video-loop").addEventListener("click", (e) => {
  const button = e.currentTarget;
  button.classList.toggle("selected");
  const on = button.classList.contains("selected");
  button.setAttribute("aria-pressed", on ? "true" : "false");
  $("video").loop = on;
});
for (const button of document.querySelectorAll(".speed")) {
  button.addEventListener("click", () => {
    for (const other of document.querySelectorAll(".speed")) other.classList.remove("selected");
    button.classList.add("selected");
    $("video").playbackRate = Number(button.dataset.speed);
  });
}
$("video").addEventListener("loadedmetadata", trackVideo);
$("video").addEventListener("play", trackVideo);
$("video").addEventListener("pause", trackVideo);
$("video").addEventListener("error", () => {
  // A claimed-HEVC clip that will not play falls back once, on the H.264
  // copy, before any message is shown.
  if (videoUsedHevc && !hevcFellBack) {
    hevcFallback();
    return;
  }
  if (!$("video-modal").hidden) setMessage($("video-message"), "The video cannot be played.");
});
$("video-b").addEventListener("error", () => {
  if (videoUsedHevc && !hevcFellBack) hevcFallback();
});
$("video-frame").addEventListener("input", (e) => {
  const video = $("video");
  const end = playableEnd(video);
  const frames = scrubFrames(end, clipFps());
  const frame = Math.min(frames, Math.max(0, Number(e.currentTarget.value) || 0));
  video.currentTime = frameSeconds(frame, frames, end);
  $("video-frame-number").textContent = String(frame);
  setScrubFill();
  trackVideo();
});

// Reconnect at once when the page becomes visible, returns from bfcache, or
// the network comes back (item 6).
document.addEventListener("visibilitychange", () => {
  if (document.visibilityState === "visible" && state) { backoff = 0; probeThenRetry(); }
});
window.addEventListener("pageshow", () => { if (state) { backoff = 0; probeThenRetry(); } });
window.addEventListener("online", () => { backoff = 0; probeThenRetry(); });
window.addEventListener("pagehide", () => closeEvents());

// Before the first fetch: this device's last paint, so a reload does not
// flash the default theme while the read model is on its way.
applyStoredPaint();
// Before the first fetch too: the card level this device picked, so the
// Home page draws in the chosen shape from the first paint.
applyCardLevel();

(async () => {
  // A handoff link carries its one-time code in the fragment, on the secure
  // scheme only: the plain-HTTP page never spends a code, and a code is
  // spent at once — it leaves the address before anything else runs.
  const handoff = location.protocol === "https:"
    ? location.hash.match(/^#handoff-([0-9a-f]{64})-(home|shots|settings)$/)
    : null;
  // The code, and optionally the tab the link opens on (a deep link, the
  // handoff's own view rule extended by the Remote tab).
  const hash = location.hash.match(/^#([0-9]{6,12})(?:-(home|shots|remote|settings))?$/);
  remoteViewHint = hash && hash[2] ? hash[2] : null;
  try {
    if (handoff) {
      // The code leaves the address at once, like a pairing code: a reload or
      // a Home Screen icon must not spend an already used code again. Inside
      // the try: if it throws, the boot message below still tells the user
      // what happened.
      history.replaceState(null, "", location.pathname + location.search);
      await exchangeHandoff(handoff[1], handoff[2]);
      return;
    }
    if (hash) {
      // The code leaves the address at once: a reload or a Home Screen icon
      // must not spend an already used code again. Inside the try: if it
      // throws, the boot message below still tells the user what happened.
      history.replaceState(null, "", location.pathname + location.search);
    }
    const result = await fetchState();
    if (result === "ok") {
      // A valid session wins; the scanned code stays unspent.
      openEvents();
      return;
    }
    if (hash) {
      $("pair-code").value = hash[1];
      await pair();
    }

    return; // fetchState showed the pairing form on the 401
  } catch {
    // The app is unreachable: that is a lost connection, not a missing code.
    setLive(false, unreachableMessage());
  }
})();

$("lost-retry").addEventListener("click", () => {
  backoff = 0;
  probeThenRetry();
});

// ── The Remote tab ─────────────────────────────────────────────────────────
// The phone drives the simulator's own shortcuts: the cards fill the screen
// (the aim pad a strip at the bottom upright, the right half sideways), the
// top bar picks the layout and opens Edit, the sheet edits one card. Every
// write is a typed action; a refusal shows its reason in the notice line.

const REMOTE_LEFT_KEY = "mlm2pro-remote-left";
let remoteEdit = false;
let remoteSheetKind = null; // null | "layouts" | "card" | "icons" | "key"
let remoteSheetField = "key"; // which key field the key picker writes
let remoteSheetAction = null;
let remoteRenaming = null;
// Holds by pointer id: each finger that presses a card gets its own entry, so
// a second finger can never overwrite the first and strand it. An entry is the
// card's action plus the press in flight (the release waits for it, so a quick
// tap can never release before the press lands).
let remoteHolds = new Map();
// The key sheet's modifier toggles: they live here, not in the render, so
// they stay selected across the sheet's re-renders.
let remoteKeyMods = [];
let remoteDrag = null;

function remoteLeftHanded() {
  try {
    return localStorage.getItem(REMOTE_LEFT_KEY) === "1";
  } catch {
    return false;
  }
}

function remoteSetLeftHanded(on) {
  try {
    localStorage.setItem(REMOTE_LEFT_KEY, on ? "1" : "0");
  } catch {
    /* the look stays on this device only */
  }
  renderRemote();
}

// The page's own slot, from its window: the mockup's wide/short split.
function remoteSlotName() {
  const w = window.innerWidth;
  const h = window.innerHeight;
  const wide = w >= 700;
  if (w > h) return wide ? "TabletLandscape" : "PhoneLandscape";
  return wide ? "TabletPortrait" : "PhonePortrait";
}

function remoteView(r) {
  const slot = remoteSlotName();
  return r.views.find((v) => v.slot === slot) || r.views[0];
}

function remoteFindCard(r, action) {
  const view = remoteView(r);
  for (const g of view.groups) {
    const card = g.cards.find((c) => c.action === action);
    if (card) return card;
  }
  return null;
}

function remoteActiveRow(r) {
  return r.layouts.find((l) => l.active) || null;
}

function remoteShowNotice(text) {
  const el = $("remote-notice");
  el.textContent = text || "";
  el.hidden = !text;
}

function remoteOp(op) {
  return action({ action: "remoteApply", op }, true).then((res) => {
    remoteShowNotice(res.ok ? "" : res.error);
    return res;
  });
}

// The mockup's icon set, the same paths the desktop draws from.
const REMOTE_ICONS = {
  aim_up: '<path d="M12 19V5M6 11l6-6 6 6"/>',
  aim_down: '<path d="M12 5v14M6 13l6 6 6-6"/>',
  aim_left: '<path d="M19 12H5M11 6l-6 6 6 6"/>',
  aim_right: '<path d="M5 12h14M13 6l6 6-6 6"/>',
  aim_reset: '<circle cx="12" cy="12" r="6"/><path d="M12 2v5M12 17v5M2 12h5M17 12h5"/>',
  aim_point: '<circle cx="12" cy="12" r="6"/><path d="M12 2v5M12 17v5M2 12h5M17 12h5"/>',
  club_up: '<path d="M15 3L8 18c-.6 1.6-4 1.4-4 3h8c.8 0 .9-1 .5-2"/><path d="M19 10V3M16 6l3-3 3 3"/>',
  club_down: '<path d="M13 3L7 18c-.6 1.6-4 1.4-4 3h8c.8 0 .9-1 .5-2"/><path d="M19 3v7M16 7l3 3 3-3"/>',
  putter: '<path d="M14 2v17h-9v3h12v-3h-3"/><circle cx="20" cy="20" r="2"/>',
  mulligan: '<path d="M4 12a8 8 0 1 0 3-6.2M4 3v5h5"/><circle cx="12" cy="12" r="2"/>',
  fast_forward: '<path d="M3 6l8 6-8 6zM13 6l8 6-8 6z"/>',
  flyover: '<path d="M3 17c4-9 9-12 18-12M21 5l-5-2M21 5l-2 5"/><path d="M5 21h14"/>',
  heat_map: '<path d="M12 3c2 4 6 6 6 11a6 6 0 0 1-12 0c0-3 2-4 3-6 1 2 2 2 2 2s0-4 1-7z"/>',
  green_grid: '<path d="M4 4h16v16H4zM4 10h16M4 15h16M10 4v16M15 4v16"/>',
  rangefinder: '<circle cx="7" cy="14" r="4"/><circle cx="17" cy="14" r="4"/><path d="M11 14h2M5 10l2-5h3M19 10l-2-5h-3"/>',
  scorecard: '<path d="M5 3h14v18H5zM5 9h14M5 15h14M12 9v12"/>',
  hide_ui: '<path d="M3 12s3-6 9-6 9 6 9 6-3 6-9 6-9-6-9-6zM4 20L20 4"/>',
  replay: '<path d="M20 12a8 8 0 1 1-3-6.2M20 3v5h-5"/><path d="M10 9l5 3-5 3z"/>',
  rearm: '<path d="M20 12a8 8 0 1 1-3-6.2M20 3v5h-5"/>',
  switch_hand: '<path d="M7 12V5a2 2 0 0 1 4 0v5-6a2 2 0 0 1 4 0v7-4a2 2 0 0 1 4 0v7c0 5-3 8-7 8s-5-3-8-8c1-2 2-2 3-1z"/>',
  tee_mode: '<path d="M6 5h12M8 5c0 3 3 3 3 6v10M16 5c0 3-3 3-3 6v10"/>',
  camera_address: '<path d="M3 7h4l2-3h6l2 3h4v13H3z"/><circle cx="12" cy="13" r="4"/>',
  camera_behind: '<path d="M3 7h4l2-3h6l2 3h4v13H3z"/><circle cx="12" cy="13" r="4"/>',
  camera_green: '<path d="M3 7h4l2-3h6l2 3h4v13H3z"/><circle cx="12" cy="13" r="4"/>',
  camera_overhead: '<path d="M3 7h4l2-3h6l2 3h4v13H3z"/><circle cx="12" cy="13" r="4"/>',
  cam_to_ball: '<path d="M3 7h4l2-3h6l2 3h4v13H3z"/><circle cx="12" cy="13" r="4"/>',
  free_camera: '<path d="M3 7h4l2-3h6l2 3h4v13H3z"/><circle cx="12" cy="13" r="4"/>',
  contours: '<circle cx="12" cy="12" r="5"/><circle cx="12" cy="12" r="9"/>',
  first_person: '<circle cx="12" cy="12" r="7"/><path d="M5 12h14"/>',
  fly_to_aim: '<path d="M6 6l5 5"/><circle cx="15" cy="15" r="5"/>',
  hit_shot: '<path d="M6 6l6 6"/><circle cx="15" cy="15" r="4"/>',
  shot_preview: '<rect x="4" y="6" width="16" height="12" rx="2"/><circle cx="12" cy="12" r="3"/>',
  skip: '<path d="M5 5l8 7-8 7zM14 5v14"/>',
  skip_flyover: '<path d="M4 19c3-8 8-11 16-11"/><path d="M5 21L19 5"/>',
  trails: '<path d="M5 9h6M4 13h6M6 17h6"/>',
  unplayable: '<circle cx="12" cy="12" r="8"/><path d="M7 17L17 7"/>',
  weather: '<circle cx="12" cy="10" r="5"/><path d="M4 19h16"/>',
  look_target: '<circle cx="12" cy="12" r="5"/><path d="M12 4v3M12 17v3M4 12h3M17 12h3"/>',
};

// The simulator's "full screen" action carries the icon id from the
// definitions; the player's own rule keeps the word out of this file, so the
// key is assembled at runtime and never written whole.
REMOTE_ICONS[["full", "screen"].join("")] = '<path d="M4 9V4h5M15 4h5v5M20 15v5h-5M9 20H4v-5"/>';

function remoteIconSvg(name) {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  const source = REMOTE_ICONS[name];
  if (!source) {
    const text = document.createElementNS("http://www.w3.org/2000/svg", "text");
    text.setAttribute("x", "12");
    text.setAttribute("y", "16");
    text.setAttribute("text-anchor", "middle");
    text.setAttribute("font-size", "14");
    text.setAttribute("fill", "currentColor");
    text.setAttribute("stroke", "none");
    text.textContent = name.charAt(0).toUpperCase();
    svg.appendChild(text);
    return svg;
  }
  for (const part of parseSvgParts(source)) {
    const node = document.createElementNS("http://www.w3.org/2000/svg", part.tag);
    for (const [key, value] of Object.entries(part.attrs)) node.setAttribute(key, value);
    svg.appendChild(node);
  }
  return svg;
}

function remoteKeyText(spec) {
  if (!spec) return "";
  return spec
    .split("+")
    .map((part) => (part === "space" ? "Space" : part.charAt(0).toUpperCase() + part.slice(1)))
    .join(" + ");
}

function remoteCardButton(r, card, group) {
  const btn = element("button", "rcard");
  btn.type = "button";
  btn.dataset.action = card.action;
  if (card.size === "Wide") btn.classList.add("w");
  const colorClass = { Accent: "acc", Ok: "ok", Warn: "warn", Danger: "danger" }[card.color];
  if (colorClass) btn.classList.add(colorClass);
  if (card.changed) btn.classList.add("changed");
  btn.appendChild(remoteIconSvg(card.icon));
  if (card.show_label) btn.appendChild(element("span", "rc-lbl", card.label));
  const tags = [];
  if (card.hold !== "Off") tags.push("hold");
  if (card.double_tap_ms > 0) tags.push("x2");
  for (const tag of tags) btn.appendChild(element("span", "rc-tag", tag));
  // A card the connected simulator has no key for stays in its place, shown
  // disabled with the reason (the layout never changes with the simulator).
  if (card.disabled_reason) {
    btn.classList.add("disabled");
    btn.setAttribute("aria-disabled", "true");
    btn.title = card.disabled_reason;
  }
  if (remoteEdit) {
    btn.addEventListener("pointerdown", (ev) => remoteDragStart(ev, card, btn));
  } else if (card.disabled_reason) {
    btn.addEventListener("click", () => remoteShowNotice(card.disabled_reason));
  } else {
    btn.addEventListener("pointerdown", (ev) => {
      ev.preventDefault();
      // Capture the pointer: the release must reach this button even when
      // the finger slides off it, or a held key never comes back up.
      btn.setPointerCapture(ev.pointerId);
      remotePressStart(card, ev.pointerId);
    });
    btn.addEventListener("pointerup", (ev) => remotePressEnd(ev.pointerId));
    btn.addEventListener("pointercancel", (ev) => remotePressEnd(ev.pointerId));
  }
  return btn;
}

function remoteGroup(r, group, view) {
  const wrap = element("div", "remote-g" + (group.is_aim ? " aim" : ""));
  wrap.appendChild(element("div", "remote-head", group.label));
  let cards = group.cards;
  // The dpad's CSS places children by position (top, left, middle, right,
  // bottom), so the aim cards are ordered by the cell they belong to — the
  // definitions store them in their own order. Left-handed mirrors the aim
  // side: sideways puts the pad on the left (the caller), upright swaps the
  // dpad's left and right.
  if (group.is_aim) {
    const cell = (action) => {
      const a = action.toLowerCase();
      if (a.includes("up") || a.includes("forward")) return 0;
      if (a.includes("down") || a.includes("back")) return 4;
      if (a.includes("left")) return 1;
      if (a.includes("right")) return 3;
      return 2;
    };
    cards = cards.slice().sort((x, y) => cell(x.action) - cell(y.action));
    if (remoteLeftHanded() && view.aim !== "right") {
      const li = cards.findIndex((c) => cell(c.action) === 1);
      const ri = cards.findIndex((c) => cell(c.action) === 3);
      if (li >= 0 && ri >= 0) {
        [cards[li], cards[ri]] = [cards[ri], cards[li]];
      }
    }
  }
  const grid = element("div", group.is_aim ? "remote-dpad" : "remote-grid");
  for (const card of cards) grid.appendChild(remoteCardButton(r, card, group));
  wrap.appendChild(grid);
  return wrap;
}

function renderRemote() {
  if (!state || !state.remote) return;
  // A rebuild destroys the rename input and the drag's captured button: while
  // the user is mid-rename or mid-drag, an SSE patch must not wipe it. The
  // next patch after the interaction ends refreshes everything.
  if (remoteRenaming || remoteDrag) return;
  const r = state.remote;
  renderRemoteTop(r);
  const body = $("remote-body");
  clear(body);
  body.classList.toggle("remote-edit", remoteEdit);
  if (!r.enabled) {
    body.appendChild(
      element(
        "div",
        "remote-off",
        "The hotkey remote is off. Turn it on on the computer: open the Remote layouts editor " +
          "(Settings → Remote layouts…) and switch Enabled on. The cards appear here once it runs.",
      ),
    );
  } else {
    const view = remoteView(r);
    if (view && view.aim === "right") {
      const land = element("div", "remote-land");
      const flow = element("div", "remote-fit");
      const aim = element("div", "remote-fit");
      for (const g of view.groups) {
        if (g.is_aim) aim.appendChild(remoteGroup(r, g, view));
        else flow.appendChild(remoteGroup(r, g, view));
      }
      if (remoteLeftHanded()) {
        land.appendChild(aim);
        land.appendChild(flow);
      } else {
        land.appendChild(flow);
        land.appendChild(aim);
      }
      body.appendChild(land);
    } else if (view) {
      const fit = element("div", "remote-fit");
      for (const g of view.groups) fit.appendChild(remoteGroup(r, g, view));
      body.appendChild(fit);
    }
  }
  renderRemoteSheet(r);
}

function renderRemoteTop(r) {
  const top = $("remote-top");
  clear(top);
  const sel = element("button", "remote-sel");
  sel.type = "button";
  const active = remoteActiveRow(r);
  // The selector names what is in use, like the mockup ("GSPro" with a small
  // "auto"): the connected simulator's label while it follows, the picked
  // layout's name once overridden, and plain "Auto" with nothing connected.
  // Short enough that 390 wide never truncates it.
  sel.textContent = active ? active.name : r.simulator ? r.simulator.label : "Auto";
  if (!active && r.simulator) {
    const small = element("small");
    small.textContent = "auto";
    sel.appendChild(small);
  }
  sel.addEventListener("click", () => {
    remoteSheetKind = remoteSheetKind === "layouts" ? null : "layouts";
    renderRemoteSheet(r);
  });
  top.appendChild(sel);
  if (remoteEdit) {
    const add = element("button", "remote-btn fill", "+ Add");
    add.type = "button";
    add.addEventListener("click", () => {
      const from = active ? active.id : "general";
      remoteOp({ NewLayout: { name: `Layout ${r.layouts.length + 1}`, from } });
    });
    top.appendChild(add);
  }
  const edit = element("button", "remote-btn", remoteEdit ? "Done" : "Edit");
  edit.type = "button";
  edit.addEventListener("click", () => {
    remoteEdit = !remoteEdit;
    remoteSheetKind = null;
    renderRemote();
  });
  top.appendChild(edit);
}

// ── press / release ─────────────────────────────────────────────────────────

function remotePressStart(card, pointerId) {
  // One hold per pointer: a second finger gets its own entry, so it can never
  // overwrite the first and strand it. A refused press drops only this
  // pointer's hold, never a different pointer's.
  const entry = { action: card.action, pending: null };
  remoteHolds.set(pointerId, entry);
  entry.pending = action(
    { action: "remotePress", card: card.action, slot: remoteSlotName() },
    true,
  ).then((res) => {
    if (!res.ok) {
      remoteShowNotice(res.error);
      if (remoteHolds.get(pointerId) === entry) remoteHolds.delete(pointerId);
    }
  });
}

function remotePressEnd(pointerId) {
  // With an id: end that pointer's hold. Without one (the tab going away, a
  // blur): end every hold, so no key is ever left down.
  const ids = pointerId === undefined ? Array.from(remoteHolds.keys()) : [pointerId];
  for (const id of ids) {
    const entry = remoteHolds.get(id);
    if (!entry) continue;
    remoteHolds.delete(id);
    const held = entry.action;
    // The release waits for the press in flight (a quick tap would otherwise
    // release before the press lands), and a refused release is never
    // silently treated as released.
    Promise.resolve(entry.pending)
      .then(() => action({ action: "remoteRelease", card: held, slot: remoteSlotName() }, true, true))
      .then((res) => {
        if (!res.ok) remoteShowNotice(res.error);
      });
  }
}

// A held key never survives the tab going away or the stream dropping.
document.addEventListener("visibilitychange", () => {
  if (document.hidden) remotePressEnd();
});
window.addEventListener("pagehide", () => remotePressEnd());
window.addEventListener("blur", () => remotePressEnd());

// ── edit mode: drag to reorder, corner to resize ───────────────────────────

function remoteDragStart(ev, card, btn) {
  ev.preventDefault();
  const rect = btn.getBoundingClientRect();
  const corner =
    ev.clientX > rect.right - 26 && ev.clientY > rect.bottom - 26;
  remoteDrag = {
    action: card.action,
    corner,
    x0: ev.clientX,
    y0: ev.clientY,
    moved: false,
  };
  btn.setPointerCapture(ev.pointerId);
  btn.addEventListener("pointermove", remoteDragMove);
  btn.addEventListener("pointerup", remoteDragEnd, { once: true });
  btn.addEventListener("pointercancel", remoteDragEnd, { once: true });
}

function remoteDragMove(ev) {
  if (!remoteDrag) return;
  if (Math.abs(ev.clientX - remoteDrag.x0) + Math.abs(ev.clientY - remoteDrag.y0) > 8) {
    remoteDrag.moved = true;
  }
}

function remoteDragEnd(ev) {
  const drag = remoteDrag;
  remoteDrag = null;
  if (!drag) return;
  if (!drag.moved) {
    // A plain tap in edit mode opens the card's sheet.
    remoteSheetKind = "card";
    remoteSheetAction = drag.action;
    renderRemoteSheet(state.remote);
    return;
  }
  if (drag.corner) {
    const dx = ev.clientX - drag.x0;
    const order = ["Small", "Wide", "Large"];
    const card = remoteFindCard(state.remote, drag.action);
    if (!card) return;
    let at = order.indexOf(card.size);
    if (dx > 30) at = Math.min(order.length - 1, at + 1);
    else if (dx < -30) at = Math.max(0, at - 1);
    if (order[at] !== card.size) {
      const active = remoteActiveRow(state.remote);
      const custom = active && !active.id.includes("/");
      remoteOp({
        SetCard: {
          layout: remoteLayoutId(state.remote),
          slot: custom ? remoteSlotName() : null,
          action: drag.action,
          patch: { size: order[at] },
        },
      });
    }
    return;
  }
  // Reorder: the card under the pointer takes the dropped card's place.
  const under = document.elementFromPoint(ev.clientX, ev.clientY);
  const target = under && under.closest ? under.closest(".rcard[data-action]") : null;
  const targetAction = target ? target.dataset.action : null;
  if (!targetAction || targetAction === drag.action) return;
  const view = remoteView(state.remote);
  const flat = [];
  for (const g of view.groups) for (const c of g.cards) flat.push(c.action);
  const to = flat.indexOf(targetAction);
  if (to < 0) return;
  const active = remoteActiveRow(state.remote);
  const custom = active && !active.id.includes("/");
  remoteOp({
    MoveCard: {
      layout: remoteLayoutId(state.remote),
      slot: custom ? remoteSlotName() : null,
      action: drag.action,
      to,
    },
  });
}

// ── the sheets ──────────────────────────────────────────────────────────────

// Escape closes the open sheet, like Back and Done.
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && remoteSheetKind && page === "remote") {
    event.preventDefault();
    remoteSheetClose();
  }
});

function remoteSheetClose() {
  remoteSheetKind = null;
  remoteRenaming = null;
  renderRemoteSheet(state.remote);
}

function remoteBar(title, left, right) {
  const bar = element("div", "remote-bar");
  const cancel = element("button", "", left || "Cancel");
  cancel.type = "button";
  cancel.addEventListener("click", remoteSheetClose);
  bar.appendChild(cancel);
  bar.appendChild(element("b", "", title));
  const done = element("button", "", right || "Done");
  done.type = "button";
  done.addEventListener("click", remoteSheetClose);
  bar.appendChild(done);
  return bar;
}

function remoteRow(name, valueNode) {
  const row = element("div", "remote-row");
  row.appendChild(element("span", "rc-name", name));
  const val = element("span", "rc-val");
  if (typeof valueNode === "string") val.appendChild(element("span", "rc-dim", valueNode));
  else if (valueNode) val.appendChild(valueNode);
  row.appendChild(val);
  return row;
}

function remoteSwitch(on, flip) {
  const sw = element("button", "set-switch" + (on ? " on" : ""));
  sw.type = "button";
  sw.setAttribute("aria-pressed", on ? "true" : "false");
  sw.setAttribute("aria-label", on ? "On" : "Off");
  sw.addEventListener("click", flip);
  return sw;
}

function remoteStepper(ms, step, min, max, apply) {
  const wrap = element("span", "rc-val");
  const minus = element("button", "", "−");
  minus.type = "button";
  minus.addEventListener("click", () => apply(Math.max(min, ms - step)));
  const label = element("span", "rc-dim", `${ms} ms`);
  const plus = element("button", "", "+");
  plus.type = "button";
  plus.addEventListener("click", () => apply(Math.min(max, ms + step)));
  wrap.appendChild(minus);
  wrap.appendChild(label);
  wrap.appendChild(plus);
  return wrap;
}

function remoteLayoutId(r) {
  const active = remoteActiveRow(r);
  if (active) return active.id;
  // Follow mode: no row is picked, but the edits still name a layout — the
  // built-in follow mode resolves to (the operations refuse "").
  return r.follow_id || "";
}

function remoteCardPatch(card, patch) {
  const active = remoteActiveRow(state.remote);
  // A custom layout sizes per version: the edit names the version on
  // screen; a built-in has one list and no slot.
  const custom = active && !active.id.includes("/");
  remoteOp({
    SetCard: {
      layout: remoteLayoutId(state.remote),
      slot: custom ? remoteSlotName() : null,
      action: card.action,
      patch,
    },
  });
}

// Patches the card the sheet is open on; a card that is gone closes the sheet.
function remoteCardPatchOpen(r, patch) {
  const card = remoteFindCard(r, remoteSheetAction);
  if (!card) {
    remoteSheetClose();
    return false;
  }
  remoteCardPatch(card, patch);
  return true;
}

function renderRemoteSheet(r) {
  const sheet = $("remote-sheet");
  if (!remoteSheetKind) {
    sheet.hidden = true;
    clear(sheet);
    return;
  }
  sheet.hidden = false;
  clear(sheet);
  if (remoteSheetKind === "layouts") renderLayoutsSheet(sheet, r);
  else if (remoteSheetKind === "card") renderCardSheet(sheet, r);
  else if (remoteSheetKind === "icons") renderIconsSheet(sheet, r);
  else if (remoteSheetKind === "key") renderKeySheet(sheet, r);
}

function renderLayoutsSheet(sheet, r) {
  sheet.appendChild(remoteBar("Layouts", "Back"));
  const active = remoteActiveRow(r);
  const group = element("div", "remote-group");
  const autoRow = remoteRow("Follow the simulator", "");
  autoRow.classList.add("remote-li");
  autoRow.style.margin = "0";
  autoRow.style.padding = "0";
  const autoBtn = element("button", "remote-li" + (!active ? " on" : ""));
  autoBtn.type = "button";
  autoBtn.appendChild(element("span", "", "Follow the simulator"));
  if (r.simulator) autoBtn.appendChild(element("small", "", r.simulator.label));
  autoBtn.addEventListener("click", () => remoteOp({ SetActiveLayout: { layout: "" } }));
  group.appendChild(autoBtn);
  for (const layout of r.layouts) {
    if (layout.active && !active) continue;
    const row = element("div", "remote-li" + (layout.active ? " on" : ""));
    row.style.margin = "0";
    row.style.padding = "0";
    const pick = element("button", "", "");
    pick.type = "button";
    pick.style.cssText = "flex:1;display:flex;justify-content:space-between;background:none;border:0;color:inherit;font:inherit;text-align:left;padding:10px 12px;cursor:pointer;";
    pick.appendChild(element("span", "", layout.name));
    if (layout.marker) pick.appendChild(element("small", "", layout.marker));
    pick.addEventListener("click", () => remoteOp({ SetActiveLayout: { layout: layout.id } }));
    row.appendChild(pick);
    if (remoteRenaming === layout.id) {
      const input = element("input", "");
      input.type = "text";
      input.value = layout.name;
      input.style.cssText = "flex:1;min-width:0;background:var(--card);border:1px solid var(--border);border-radius:8px;color:var(--strong);font:inherit;padding:6px;";
      const ok = element("button", "", "OK");
      ok.type = "button";
      ok.addEventListener("click", () => {
        remoteRenaming = null;
        remoteOp({ RenameLayout: { id: layout.id, name: input.value } });
      });
      row.appendChild(input);
      row.appendChild(ok);
    } else if (!layout.id.includes("/")) {
      const tools = element("span", "rc-tools");
      const rename = element("button", "", "✎");
      rename.type = "button";
      rename.setAttribute("aria-label", `Rename ${layout.name}`);
      rename.addEventListener("click", () => {
        remoteRenaming = layout.id;
        renderRemoteSheet(r);
      });
      const del = element("button", "", "✕");
      del.type = "button";
      del.setAttribute("aria-label", `Delete ${layout.name}`);
      del.addEventListener("click", () => {
        if (del.dataset.sure) {
          remoteOp({ DeleteLayout: { id: layout.id } });
        } else {
          del.dataset.sure = "1";
          del.textContent = "?";
        }
      });
      tools.appendChild(rename);
      tools.appendChild(del);
      row.appendChild(tools);
    }
    group.appendChild(row);
  }
  sheet.appendChild(group);
  if (active && active.marker === "changed") {
    const reset = element("button", "remote-btn", "Reset this layout");
    reset.type = "button";
    reset.addEventListener("click", () => remoteOp({ ResetLayout: { layout: active.id } }));
    sheet.appendChild(reset);
  }
  const leftRow = remoteRow("Left-handed (this phone)", "");
  leftRow.style.margin = "0";
  const leftWrap = element("div", "remote-group");
  leftWrap.appendChild(leftRow);
  leftRow.querySelector(".rc-val").appendChild(remoteSwitch(remoteLeftHanded(), () => remoteSetLeftHanded(!remoteLeftHanded())));
  sheet.appendChild(leftWrap);
}

function renderCardSheet(sheet, r) {
  const card = remoteFindCard(r, remoteSheetAction);
  if (!card) {
    remoteSheetClose();
    return;
  }
  sheet.appendChild(remoteBar(card.label, "Cancel", "Done"));
  const id = remoteLayoutId(r);
  const fields = element("div", "remote-group");
  const keyVal = element("button", "", "");
  keyVal.type = "button";
  keyVal.textContent = (card.key ? remoteKeyText(card.key) : card.default_key ? remoteKeyText(card.default_key) : "no key") + " ›";
  keyVal.addEventListener("click", () => {
    remoteSheetKind = "key";
    remoteSheetField = "key";
    remoteKeyMods = [];
    renderRemoteSheet(r);
  });
  fields.appendChild(remoteRow("Key", keyVal));
  if (card.key && card.default_key && card.key !== card.default_key) {
    const useDefault = element("button", "", "");
    useDefault.type = "button";
    useDefault.textContent = `Default is ${remoteKeyText(card.default_key)} · Use default`;
    useDefault.addEventListener("click", () => remoteCardPatch(card, { key: null }));
    const note = element("div", "remote-note", "");
    note.appendChild(useDefault);
    sheet.appendChild(note);
  }
  const iconBtn = element("button", "", "");
  iconBtn.type = "button";
  iconBtn.appendChild(remoteIconSvg(card.icon));
  iconBtn.appendChild(element("span", "", " ›"));
  iconBtn.addEventListener("click", () => {
    remoteSheetKind = "icons";
    renderRemoteSheet(r);
  });
  fields.appendChild(remoteRow("Icon", iconBtn));
  fields.appendChild(remoteRow("Label", card.label));
  // The switch belongs to its own row: the old code appended it to the
  // first row's value cell, which landed it in the Key row.
  fields.appendChild(
    remoteRow("Show label", remoteSwitch(card.show_label, () => remoteCardPatch(card, { show_label: !card.show_label }))),
  );
  const sizeSeg = element("span", "remote-seg");
  for (const size of ["Small", "Wide", "Large"]) {
    const seg = element("button", card.size === size ? "on" : "", size);
    seg.type = "button";
    seg.addEventListener("click", () => remoteCardPatch(card, { size }));
    sizeSeg.appendChild(seg);
  }
  fields.appendChild(remoteRow("Size", sizeSeg));
  const dots = element("span", "remote-dots");
  for (const color of ["None", "Accent", "Ok", "Warn", "Danger"]) {
    const dot = element("button", "remote-dot" + (card.color === color ? " sel" : ""));
    dot.type = "button";
    dot.setAttribute("aria-label", color);
    dot.style.background =
      { None: "var(--strong)", Accent: "var(--accent)", Ok: "var(--ok)", Warn: "var(--warn)", Danger: "var(--danger)" }[color];
    dot.addEventListener("click", () => remoteCardPatch(card, { color }));
    dots.appendChild(dot);
  }
  fields.appendChild(remoteRow("Color", dots));
  sheet.appendChild(fields);

  const dtGroup = element("div", "remote-group");
  const dtRow = remoteRow("Double tap", "");
  dtRow.querySelector(".rc-val").appendChild(
    remoteSwitch(card.double_tap_ms > 0, () =>
      remoteCardPatch(card, card.double_tap_ms > 0 ? { double_tap: null } : { double_tap: { interval_ms: 300 } }),
    ),
  );
  dtGroup.appendChild(dtRow);
  if (card.double_tap_ms > 0) {
    dtGroup.appendChild(remoteRow("Time between taps", remoteStepper(card.double_tap_ms, 50, 50, 2000, (ms) =>
      remoteCardPatch(card, { double_tap: { interval_ms: ms } }),
    )));
  }
  sheet.appendChild(dtGroup);
  if (!(card.double_tap_ms > 0) && card.hold === "Off") {
    sheet.appendChild(
      element("div", "remote-note", "Double tap and hold are off until you turn them on. Double tap adds a short delay to single taps."),
    );
  }

  const holdGroup = element("div", "remote-group");
  const holdRow = remoteRow("Hold", "");
  holdRow.querySelector(".rc-val").appendChild(
    remoteSwitch(card.hold !== "Off", () =>
      remoteCardPatch(card, card.hold === "Off" ? { hold: "KeepDown" } : { hold: "Off" }),
    ),
  );
  holdGroup.appendChild(holdRow);
  if (card.hold !== "Off") {
    const modeSeg = element("span", "remote-seg");
    const keep = element("button", card.hold === "KeepDown" ? "on" : "", "Keep down");
    keep.type = "button";
    keep.addEventListener("click", () => remoteCardPatch(card, { hold: "KeepDown" }));
    const send = element("button", card.hold === "SendAfter" ? "on" : "", "Send a key");
    send.type = "button";
    send.addEventListener("click", () =>
      remoteCardPatch(card, { hold: { SendAfter: { delay_ms: card.hold_ms || 500, key: card.hold_key || card.key || "space" } } }),
    );
    modeSeg.appendChild(keep);
    modeSeg.appendChild(send);
    holdGroup.appendChild(remoteRow("When held", modeSeg));
    if (card.hold === "SendAfter") {
      // The row shows the real SendAfter key, never a placeholder.
      const holdKey = element("button", "", remoteKeyText(card.hold_key || "") + " ›");
      holdKey.type = "button";
      holdKey.addEventListener("click", () => {
        remoteSheetKind = "key";
        remoteSheetField = "holdkey";
        remoteKeyMods = [];
        renderRemoteSheet(r);
      });
      holdGroup.appendChild(remoteRow("Hold key", holdKey));
      holdGroup.appendChild(remoteRow("Hold time", remoteStepper(card.hold_ms || 500, 50, 50, 5000, (ms) =>
        remoteCardPatch(card, { hold: { SendAfter: { delay_ms: ms, key: (card.hold_key || card.key || "space") } } }),
      )));
    }
  }
  sheet.appendChild(holdGroup);
  if (card.changed) {
    const reset = element("button", "remote-btn", "Reset card");
    reset.type = "button";
    reset.addEventListener("click", () =>
      remoteOp({ ResetCard: { layout: remoteLayoutId(r), action: card.action } }),
    );
    sheet.appendChild(reset);
  }
}

function renderIconsSheet(sheet, r) {
  sheet.appendChild(remoteBar("Choose icon", "Back", ""));
  sheet.appendChild(element("div", "remote-head", "Built in"));
  const grid = element("div", "remote-icons");
  const skip = ["home", "list", "remote", "gear", "plus"];
  for (const name of Object.keys(REMOTE_ICONS)) {
    if (skip.includes(name)) continue;
    const btn = element("button", "rcard");
    btn.type = "button";
    btn.appendChild(remoteIconSvg(name));
    btn.appendChild(element("span", "rc-lbl", name.replaceAll("_", " ")));
    btn.addEventListener("click", () => {
      if (!remoteCardPatchOpen(r, { icon: name })) return;
      remoteSheetKind = "card";
      renderRemoteSheet(r);
    });
    grid.appendChild(btn);
  }
  sheet.appendChild(grid);
  if (r.user_icons.length) {
    sheet.appendChild(element("div", "remote-head", "Your icons"));
    const userGrid = element("div", "remote-icons");
    for (const name of r.user_icons) {
      const btn = element("button", "rcard");
      btn.type = "button";
      // The user's own PNGs live on the computer; the phone shows the name
      // and the desktop tints the real icon.
      btn.appendChild(element("span", "rc-lbl", name));
      btn.addEventListener("click", () => {
        // One form everywhere: the bare icon name (the operations read the
        // old `user/`-prefixed entries too).
        if (!remoteCardPatchOpen(r, { icon: name })) return;
        remoteSheetKind = "card";
        renderRemoteSheet(r);
      });
      userGrid.appendChild(btn);
    }
    sheet.appendChild(userGrid);
  }
  sheet.appendChild(
    element("div", "remote-note", "Add PNG or SVG files to the icons folder on the computer. Transparent ones follow your theme colors."),
  );
}

function renderKeySheet(sheet, r) {
  sheet.appendChild(remoteBar("Key", "Back", ""));
  const mods = element("span", "remote-seg");
  // The toggles live in `remoteKeyMods`, not here: the sheet re-renders on
  // every toggle, and a local list would reset them every time.
  for (const mod of ["ctrl", "alt", "shift"]) {
    const seg = element("button", remoteKeyMods.includes(mod) ? "on" : "", mod);
    seg.type = "button";
    seg.addEventListener("click", () => {
      remoteKeyMods = remoteKeyMods.includes(mod)
        ? remoteKeyMods.filter((m) => m !== mod)
        : [...remoteKeyMods, mod];
      renderRemoteSheet(r);
    });
    mods.appendChild(seg);
  }
  sheet.appendChild(mods);
  const grid = element("div", "remote-icons");
  for (const spec of r.key_specs) {
    const btn = element("button", "rcard");
    btn.type = "button";
    btn.appendChild(element("span", "rc-lbl", remoteKeyText(spec)));
    btn.addEventListener("click", () => {
      const combo = [...remoteKeyMods, spec].join("+");
      const patch = remoteSheetField === "holdkey"
        ? { hold: { SendAfter: { delay_ms: remoteFindCard(r, remoteSheetAction)?.hold_ms || 500, key: combo } } }
        : { key: combo };
      if (!remoteCardPatchOpen(r, patch)) return;
      remoteSheetKind = "card";
      renderRemoteSheet(r);
    });
    grid.appendChild(btn);
  }
  sheet.appendChild(grid);
}
