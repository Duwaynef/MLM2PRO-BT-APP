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

function setTheme(theme) {
  const names = {
    accent: "--accent", onAccent: "--on-accent", surface: "--surface", panel: "--panel",
    card: "--card", stripe: "--stripe", button: "--button", hover: "--hover",
    border: "--border", text: "--text", strong: "--strong", muted: "--muted",
    ok: "--ok", warn: "--warn", danger: "--danger",
  };
  for (const [key, cssName] of Object.entries(names)) {
    if (theme[key]) document.documentElement.style.setProperty(cssName, theme[key]);
  }
  document.documentElement.style.colorScheme = theme.dark ? "dark" : "light";
  const meta = document.querySelector('meta[name="theme-color"]');
  if (meta) meta.content = theme.surface;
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
function statusClass(text) {
  const t = (text || "").toLowerCase();
  if (t.includes("failed") || t.includes("error") || t.includes("expired")) return "danger";
  if (t.includes("connecting") || t.includes("attempting") || t.includes("looking") || t.includes("searching")) return "connecting";
  if (t.includes("disconnected") || t.includes("not connected")) return "warn";
  if (t.includes("connected") || t.includes("success")) return "ok";
  return "";
}

function setLive(next, detail) {
  live = next;
  $("lost").hidden = next;
  if (!next && detail) $("lost-detail").textContent = detail;
  if (!next) pauseVideo();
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
  // The first renders happened while the app was hidden: sizes measured
  // zero then, so equalise and fit now that the page is on screen.
  reEqualVideos();
  fitRecentList();
}

function showPage(name) {
  page = name;
  for (const tab of ["home", "shots", "settings"]) {
    $(`tab-${tab}`).classList.toggle("selected", tab === name);
    $(`tab-${tab}`).setAttribute("aria-selected", tab === name ? "true" : "false");
    $(`page-${tab}`).hidden = tab !== name;
  }
}

// ── Server connection (item 6) ─────────────────────────────────────────────

async function fetchState() {
  const response = await fetchWithTimeout(
    "/api/state",
    { credentials: "same-origin" },
    8000,
  );
  if (response.status === 401) {
    showPair("Pair this device first.");
    return "pair";
  }
  if (!response.ok) throw new Error("state");
  state = await response.json();
  showApp();
  setLive(true);
  render();
  return "ok";
}

function closeEvents() {
  if (events) { events.close(); events = null; }
  eventsOpen = false;
  if (watchdog) { clearInterval(watchdog); watchdog = null; }
}

function scheduleReconnect() {
  if (reconnectTimer) return;
  const delay = backoff === 0 ? 500 : Math.min(backoff * 2, 15000);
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
  });
  source.addEventListener("patch", (event) => {
    if (!state) return;
    const patch = JSON.parse(event.data);
    for (const [key, value] of Object.entries(patch)) state[key] = value;
    lastMessageAt = Date.now();
    backoff = 0;
    setLive(true);
    render();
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
      setMessage($("pair-message"), body.error || "That code is not correct any more.");
    }
  } catch {
    setMessage($("pair-message"), unreachableMessage());
  } finally {
    button.disabled = false;
  }
}

function action(payload) {
  if (!live) return Promise.resolve();
  return fetch("/api/action", {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  })
    .then(async (response) => {
      if (response.status === 401) { showPair("Pair this device again."); return; }
      const body = await response.json().catch(() => ({}));
      if (!response.ok) {
        toast(body.error || "That change was refused.");
        // A refused change must not leave the control on the refused value.
        lastSettings = "";
        renderSettings();
      }
    })
    .catch(() => {
      setLive(false, "Reconnecting…");
      lastSettings = "";
      renderSettings();
      scheduleReconnect();
    });
}

// ── Rendering (item 7: in-place updates, nodes survive patches) ────────────

function fmt(value, digits) {
  if (!Number.isFinite(value)) return "—";
  return value.toFixed(digits);
}

const METRIC_FIELDS = [
  ["Ball Speed", "ball_speed", 1, "mph"],
  ["Club Speed", "club_speed", 1, "mph"],
  ["Smash", "smash", 2, ""],
  ["Carry (LM)", "carry", 0, "yd"],
  ["Total (LM)", "total", 0, "yd"],
  ["Side Carry (LM)", "side_carry", 0, "yd"],
  ["Apex (LM)", "apex", 0, "yd"],
  ["Spin Rate", "spin_rate", 0, "rpm"],
  ["Spin Axis", "spin_axis", 1, "°"],
  ["Launch H", "launch_horizontal", 1, "°"],
  ["Launch V", "launch_vertical", 1, "°"],
  ["Back Spin", "back_spin", 0, "rpm"],
  ["Side Spin", "side_spin", 0, "rpm"],
  ["Descent", "descent_angle", 1, "°"],
  ["Attack", "attack_angle", 1, "°"],
  ["Club Path", "club_path", 1, "°"],
  ["Face", "face_angle", 1, "°"],
  ["Loft", "dynamic_loft", 1, "°"],
  ["Impact H", "impact_horizontal", 2, "in"],
  ["Impact V", "impact_vertical", 2, "in"],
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
function renderMetrics() {
  const host = $("last-metrics");
  const last = state.last_shot;
  if (!metricTiles) {
    clear(host);
    metricTiles = METRIC_FIELDS.map(([label]) => {
      const tile = element("div", "metric");
      const value = element("div", "metric-value", "—");
      tile.appendChild(element("div", "metric-label", label));
      tile.appendChild(value);
      host.appendChild(tile);
      return value;
    });
    if (!last) host.appendChild(element("p", "weak", "No shots yet. Connect and swing!"));
  }
  const empty = host.querySelector(".weak");
  if (!last) {
    if (!empty) host.appendChild(element("p", "weak", "No shots yet. Connect and swing!"));
    for (const tile of metricTiles) tile.parentElement.hidden = true;
    return;
  }
  if (empty) empty.remove();
  // A value the unit did not measure gets no tile at all — the grid closes
  // up, like the desktop's Last Shot. The full per-shot list may still
  // show the unmeasured rows.
  METRIC_FIELDS.forEach(([label, key, digits, unit], i) => {
    const raw = last.metrics[key];
    const cell = metricTiles[i].parentElement;
    if (metricUnmeasured(key, raw)) {
      cell.hidden = true;
      // The tile is gone from the grid, but its node stays: never leave the
      // previous shot's number inside it.
      metricTiles[i].textContent = "—";
      return;
    }
    cell.hidden = false;
    let text;
    if (key === "club_speed") {
      text = fmt(raw, digits);
    } else {
      text = metricText(key, raw, digits);
    }
    const tile = metricTiles[i];
    tile.textContent = "";
    tile.appendChild(document.createTextNode(text));
    if (unit) {
      const span = element("span", "metric-unit", unit);
      if (unit === "°") span.classList.add("deg");
      tile.appendChild(span);
    }
  });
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
// same fields and the same rules as the Last Shot tiles, so the page never
// shows a different set in one place than in another.
function fillShotDetails(row, shot) {
  if (row.details === null) return;
  const sig = JSON.stringify(shot.metrics);
  if (sig === row.detailSig) return;
  row.detailSig = sig;
  clear(row.details);
  for (const [label, key, digits, unit] of METRIC_FIELDS) {
    const raw = shot.metrics[key];
    if (metricUnmeasured(key, raw)) continue;
    const item = element("div", "detail-item");
    item.appendChild(element("span", "detail-label", label));
    const text = metricText(key, raw, digits);
    item.appendChild(
      element("span", "detail-value", unit ? `${text} ${unit}` : text),
    );
    row.details.appendChild(item);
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
      const title = element("div", "shot-title");
      const sub = element("div", "shot-sub");
      const main = element("div", "shot-main");
      main.appendChild(title);
      main.appendChild(sub);
      const videos = element("div", "shot-videos");
      row = {
        element: element("div", "shot-row"),
        title,
        sub,
        videos,
        videoSig: null,
        details: null,
        detailSig: null,
      };
      row.element.appendChild(main);
      row.element.appendChild(videos);
      // Tap the row for everything the unit measured; the video buttons
      // keep their own taps.
      row.element.addEventListener("click", (event) => {
        if (event.target.closest(".video-btn")) return;
        if (row.details === null) {
          row.details = element("div", "shot-details");
          row.details.hidden = true;
          row.element.appendChild(row.details);
        }
        row.details.hidden = !row.details.hidden;
        row.element.classList.toggle("open", !row.details.hidden);
      });
      shotRowCache.set(shot.id, row);
      list.appendChild(row.element);
    }
    row.title.textContent = `${shot.club || "?"} · ${fmt(shot.metrics.ball_speed, 1)} mph`;
    const spin = Number.isFinite(shot.metrics.spin_rate) && shot.metrics.spin_rate > 0
      ? String(Math.round(shot.metrics.spin_rate)) : "—";
    row.sub.textContent = `#${shot.number} · spin ${spin} rpm · ${new Date(shot.created_at * 1000).toLocaleTimeString()}`;
    fillShotDetails(row, shot);
    // Rebuild the video buttons only when they actually change, so an in-place
    // patch does not replace a button mid-tap.
    const videoSig = JSON.stringify([live, shot.id, shot.videos.map((v) => [v.angle, v.status, v.label])]);
    if (videoSig !== row.videoSig) {
      row.videoSig = videoSig;
      clear(row.videos);
      for (const video of shot.videos) row.videos.appendChild(videoButton(shot.id, video));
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
  // The desktop colours this banner from the status text alone.
  const text = sim.status || "NOT CONNECTED";
  banner.textContent = text;
  // One line with an ellipsis: the title carries the whole text on hover.
  banner.title = text;
  banner.className = `status-banner ${statusClass(text)}`;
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

function renderMonitor() {
  const mon = state.monitor;
  $("monitor-title").textContent = mon.model || "Launch monitor";
  const banner = $("monitor-banner");
  // The colour follows the text the banner shows, so the fallback word gets
  // the desktop's colour for it too.
  const text = mon.status || "NOT CONNECTED";
  banner.textContent = text;
  // One line with an ellipsis: the title carries the whole text on hover.
  banner.title = text;
  banner.className = `status-banner ${statusClass(text)}`;
  $("monitor-battery-pill").textContent = `Batt ${mon.battery || "—"}`;
  // The bolt beside the battery while the unit charges, like the desktop
  // badge; its title says the charging state's own words.
  const charge = $("monitor-charge-pill");
  if (charge) {
    charge.hidden = mon.charging !== "charging";
    charge.title = mon.charging && mon.charging !== "unknown" ? mon.charging : "";
  }
  $("monitor-signal-pill").textContent = mon.signal ? `Sig ${mon.signal}` : "Sig —";
}

function renderLastShot() {
  const last = state.last_shot;
  $("last-club").textContent = last ? `${last.club || "?"} · #${last.number}` : "";
  renderMetrics();
  const lastVideos = $("last-videos");
  // The id is part of the signature: a new shot with the same video states
  // must still rebuild its buttons.
  const signature = last ? JSON.stringify([last.id, live, last.videos.map((v) => [v.angle, v.status])]) : "none";
  if (signature === renderLastShot.lastSignature) return;
  renderLastShot.lastSignature = signature;
  clear(lastVideos);
  if (last) for (const video of last.videos) lastVideos.appendChild(videoButton(last.id, video));
  equalVideoWidths(lastVideos);
}

function settingRow(field) {
  const row = element("div", "setting-row");
  const label = element("label", "", field.label);
  let control;
  if (field.kind === "choice") {
    control = element("select");
    for (const option of field.options) {
      const node = element("option", "", option.label);
      node.value = option.value;
      node.selected = option.value === field.value.text;
      control.appendChild(node);
    }
    control.addEventListener("change", () => {
      action({ action: "setMonitorField", key: field.key, value: { text: control.value } });
    });
  } else if (field.kind === "bool") {
    const wrap = element("div", "check-row");
    control = element("input");
    control.type = "checkbox";
    control.checked = field.value.bool;
    const text = element("span", "", field.label);
    label.remove();
    wrap.appendChild(control);
    wrap.appendChild(text);
    control.addEventListener("change", () => {
      action({ action: "setMonitorField", key: field.key, value: { bool: control.checked } });
    });
    row.appendChild(wrap);
    if (field.note) row.appendChild(element("div", "setting-note", field.note));
    return row;
  } else {
    control = element("input");
    control.type = "number";
    control.step = "any";
    control.value = String(field.value.number);
    control.addEventListener("change", () => {
      const value = Number(control.value);
      if (Number.isFinite(value)) {
        action({ action: "setMonitorField", key: field.key, value: { number: value } });
      }
    });
  }
  control.id = `setting-${field.key}`;
  label.htmlFor = control.id;
  row.appendChild(label);
  row.appendChild(control);
  if (field.note) row.appendChild(element("div", "setting-note", field.note));
  return row;
}

let lastSettings = "";
function renderSettings() {
  const serialized = JSON.stringify(state.settings);
  if (serialized === lastSettings) return;
  lastSettings = serialized;
  const form = $("settings-form");
  clear(form);
  const simulator = element("div", "setting-row");
  const simLabel = element("label", "", state.settings.simulator.label);
  const simSelect = element("select");
  simSelect.id = "setting-simulator";
  for (const option of state.settings.simulator.options) {
    const node = element("option", "", option.label);
    node.value = option.value;
    node.selected = option.value === state.settings.simulator.value.text;
    simSelect.appendChild(node);
  }
  simLabel.htmlFor = simSelect.id;
  simSelect.addEventListener("change", () => action({ action: "setSimulator", value: simSelect.value }));
  simulator.appendChild(simLabel);
  simulator.appendChild(simSelect);
  form.appendChild(simulator);
  for (const [field, key, act] of [
    [state.settings.auto_connect, "autoConnect", "setAutoConnect"],
    [state.settings.tournament_mode, "tournamentMode", "setTournamentMode"],
  ]) {
    const row = element("div", "setting-row");
    const wrap = element("div", "check-row");
    const input = element("input");
    input.type = "checkbox";
    input.checked = field.value.bool;
    input.id = `setting-${key}`;
    const label = element("label", "", field.label);
    label.htmlFor = input.id;
    wrap.appendChild(input);
    wrap.appendChild(label);
    input.addEventListener("change", () => action({ action: act, value: input.checked }));
    row.appendChild(wrap);
    form.appendChild(row);
  }
  const heading = element("h3", "", state.settings.monitor.model);
  heading.style.margin = "14px 0 4px";
  form.appendChild(heading);
  for (const field of state.settings.monitor.fields) form.appendChild(settingRow(field));
  for (const input of form.querySelectorAll("input, select")) input.disabled = !live;
}

function render() {
  if (!state) return;
  setTheme(state.theme);
  renderSimulator();
  renderMonitor();
  renderLastShot();
  renderShots();
  renderSettings();
  applyEnabled();
}

// ── Video (item 5) ─────────────────────────────────────────────────────────

async function probeVideo(shot, angle, retry) {
  const url = `/api/video/${encodeURIComponent(shot.id)}/${angle}${retry ? "?retry=1" : ""}`;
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
  return { ok: true, url };
}

async function openVideo(shot, angle, label, retry) {
  const my = ++videoRequest; // a newer open supersedes this one (quick changes).
  videoShot = shot;
  videoAngle = angle;
  videoRetryOffered = false;
  $("video-modal").hidden = false;
  $("video-title").textContent = label;
  showBar(true);
  setMessage($("video-message"), "Starting video…");
  const oldRetry = $("video-message").parentNode.querySelector(".retry-button");
  if (oldRetry) oldRetry.remove();
  const probe = await probeVideo(shot, angle, retry);
  if (my !== videoRequest) return;
  if (!probe.ok) {
    $("video").removeAttribute("src");
    if (probe.preparing) {
      setMessage($("video-message"), "That video is still being prepared.");
      setTimeout(() => {
        if (my === videoRequest && !$("video-modal").hidden) openVideo(shot, angle, label, false);
      }, 2000);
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
  // Explicit check instead of an optional chain: a missing clip keeps the
  // default frame rate instead of depending on syntax older browsers lack.
  const fps = videoShot ? videoShot.clip_fps : 0;
  return Math.max(1, fps > 0 ? fps : 15);
}

function frameSeconds(frame) {
  return (frame + 0.5) / clipFps(); // middle of the frame, not its start.
}

function pauseVideo() {
  const video = $("video");
  if (video) video.pause();
  if (videoFrameRequest) cancelAnimationFrame(videoFrameRequest);
  videoFrameRequest = 0;
}

function closeVideo() {
  pauseVideo();
  videoRequest++;
  if (barTimer) clearTimeout(barTimer);
  barTimer = 0;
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
    const duration = Number.isFinite(video.duration) ? video.duration : 0;
    const frames = Math.max(0, Math.round(duration * clipFps()) - 1);
    slider.max = String(frames);
    if (document.activeElement !== slider) {
      // Floor: seeking to the middle of frame n must not read as n+1.
      const frame = Math.min(frames, Math.floor(video.currentTime * clipFps()));
      slider.value = String(frame);
      $("video-frame-number").textContent = String(frame);
    }
    $("video-play").textContent = video.paused ? "Play" : "Pause";
    if (!video.paused) videoFrameRequest = requestAnimationFrame(step);
    else videoFrameRequest = 0;
  };
  step();
}

// ── Wiring ─────────────────────────────────────────────────────────────────

$("pair-button").addEventListener("click", pair);
$("pair-code").addEventListener("keydown", (e) => { if (e.key === "Enter") pair(); });
for (const [id, act] of [
  ["sim-connect", "simulatorConnect"],
  ["sim-cancel", "simulatorCancel"],
  ["sim-disconnect", "simulatorDisconnect"],
  ["monitor-connect", "monitorConnect"],
  ["monitor-disconnect", "monitorDisconnect"],
  ["monitor-arm", "monitorArm"],
  ["monitor-disarm", "monitorDisarm"],
]) {
  $(id).addEventListener("click", () => action({ action: act }));
}
for (const tab of ["home", "shots", "settings"]) {
  $(`tab-${tab}`).addEventListener("click", () => showPage(tab));
}
$("video-close").addEventListener("click", closeVideo);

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
$("video").addEventListener("click", () => showBar(true));
$("video-bottom").addEventListener("pointerdown", () => showBar(true));
$("video").addEventListener("play", () => showBar(true));
$("video").addEventListener("pause", () => showBar(false));
$("video-play").addEventListener("click", () => {
  const video = $("video");
  if (video.paused) video.play().catch(() => {});
  else video.pause();
  trackVideo();
});
$("video-loop").addEventListener("click", (e) => {
  e.currentTarget.classList.toggle("selected");
  $("video").loop = e.currentTarget.classList.contains("selected");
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
  if (!$("video-modal").hidden) setMessage($("video-message"), "The video cannot be played.");
});
$("video-frame").addEventListener("input", (e) => {
  const video = $("video");
  const frame = Number(e.currentTarget.value);
  video.currentTime = frameSeconds(frame);
  $("video-frame-number").textContent = String(frame);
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

(async () => {
  const hash = location.hash.match(/^#([0-9]{6,12})$/);
  try {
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
