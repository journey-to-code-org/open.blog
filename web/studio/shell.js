// The frame around every screen: Zubra UI's dashboard-shell (sidebar on a wide screen, Menu on a
// phone), Find (the command palette), the account menu, toasts, and signing in again when a session
// runs out. Screens are { title, element, actions, leave, isDirty, palette }.
import { h, toast } from "./parts/dom.js";
import { use } from "./zubra.js";
import { createRouter, parseRoute } from "./router.js";
import { signInForm } from "./screens/signin.js";
import { SCREENS } from "./screens/index.js";
import { createPostsStore } from "./parts/store.js";
import { createUndo } from "./parts/undo.js";
import { ApiError } from "./api.js";
import { sayListDate } from "./parts/post-list.js";
import { registerWorker } from "./parts/push-here.js";
import { installPrompt } from "./parts/install-state.js";
import { menuLabel } from "./parts/install-rules.js";
import { herePhone } from "./parts/notification-rules.js";
import { createJobSender } from "./parts/job-sender.js";
import { captureTitle } from "./parts/new-job-rules.js";
import { sentWords } from "./parts/job-words.js";
import { tradeSite } from "./parts/record-kinds.js";
import { say } from "./parts/words.js";
import { ask } from "./parts/dialogs.js";
import { clearVoiceCopies, voiceCopiesAtRisk } from "./parts/voice-copies.js";
import { startDecision, stepRoute } from "./parts/onboarding-rules.js";
import { clearRecordings, hasRecording } from "./parts/story-store.js";
import { researchFind } from "./parts/research-find.js";
import { areaName, areaOfRoute, areaVisible, hiddenAreas, paletteItemVisible } from "./parts/area-rules.js";
import { asksFirst } from "./parts/welcome-rules.js";
import { createAreas } from "./parts/areas-store.js";
import { createTurnedOff } from "./parts/turned-off.js";

// R14a: a co-writer sign-in (meta.account) has Writing together and nothing else; it is their Home.
const coWriterOf = (meta) => meta?.account === "co-writer";
// ONB1: an area this login tucked away leaves the navigation (its address shows the turned-off page).
const navFor = (meta) => SCREENS.filter((s) => s.nav && (!s.when || s.when(meta)) && (!s.navWhen || s.navWhen(meta)) && (!coWriterOf(meta) || s.coWriter) && (coWriterOf(meta) || areaVisible(meta, areaOfRoute({ name: s.name }))))
  .map((s) => ({ id: s.name, label: typeof s.nav === "function" ? s.nav(meta) : s.nav, href: s.name === "home" ? "#/" : `#/${s.name}` }));
const AREA = Object.fromEntries(SCREENS.map((s) => [s.name, s.area]));
// R9b: screens that hide the navigation and Find (Getting started); the account menu stays.
const FOCUS = new Set(SCREENS.filter((s) => s.chrome === "focus").map((s) => s.name));
const isMac = /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

/** The account menu: the phone in her hand (Notifications, Add to Home Screen, its jobs) before the rest. */
function accountMenu(meta, jobs) {
  if (coWriterOf(meta)) return [{ value: "signout", label: say("together.signOut") }];
  const install = menuLabel(herePhone({ navigator, window: globalThis }), installPrompt.has());
  return [
    { value: "site", label: "View my site" },
    ...(tradeSite(meta) && areaVisible(meta, "trade") ? [{ value: "new-job", label: "New job" }] : []),
    ...(jobs?.entries().length ? [{ value: "send-jobs", label: "Send waiting jobs now" }] : []),
    ...(meta.push ? [{ value: "notifications", label: "Notifications" }] : []),
    ...(install ? [{ value: "home-screen", label: install }] : []),
    { value: "helper", label: say("helper.name") },
    { value: "start", label: say("start.menu") },
    // ONB1: what this login sees, and changing it.
    { value: "what-you-use", label: say("area.menu") },
    // Business facts are in the navigation on a trade site; here otherwise, so a trade site can be started.
    ...(tradeSite(meta) || !areaVisible(meta, "trade") ? [] : [{ value: "business", label: "Business facts" }]),
    { value: "signout", label: "Sign out" },
  ];
}

export async function startShell(root, api, meta, { fresh = false } = {}) {
  await use("dashboard-shell", "command-palette", "action-button", "modal-dialog", "toast-region");
  let NAV = navFor(meta);
  const siteName = meta.siteTitle || "Your site";
  rememberSiteName(siteName);
  // The name under the icon when she adds it to her Home Screen (the manifest says the same).
  const shortName = meta.siteTitle && meta.siteTitle.length <= 12 ? meta.siteTitle : "My blog";
  document.querySelector('meta[name="apple-mobile-web-app-title"]')?.setAttribute("content", shortName);
  const posts = createPostsStore(api);
  // R4: one sender per window, so a job kept with no signal goes when it comes back, from any screen.
  const coWriter = coWriterOf(meta);
  // A co-writer sign-in keeps no jobs: nothing on this phone is sent as them.
  const jobs = coWriter ? { entries: () => [], available: () => true, start: async () => {}, watch() {}, subscribe() {}, sendNow() {} }
    : createJobSender({ api, meta, title: (record) => captureTitle(record.fields, new Date(record.createdAt), meta.job?.services || []) });
  const context = { api, meta, siteName, posts, jobs, go: (hash) => router.go(hash) };
  // ONB1: this login's areas. Any change repaints the navigation, the account menu and Find.
  context.areas = createAreas({ api, meta, onChange: () => repaintAreas() });
  if (meta.onboarding?.practice === true) context.areas.rehearse();
  let shellReady = false;
  function repaintAreas() {
    NAV = navFor(meta);
    if (!shellReady) return;
    shell.nav = NAV;
    shell.menu = accountMenu(meta, jobs);
    palette.items = withBase(router.current()?.palette || paletteScreen);
  }
  async function turnOn(id) {
    const saved = await context.areas.turn(id, true);
    if (saved.ok || saved.code === "stale") toast(say("area.turnedOn", { area: areaName(id) }));
    else toast(saved.code === "no-signal" ? say("area.noSignal") : say("area.turnOnFailed"), { variant: "warning" });
  }
  // A change made in another window shows when she comes back to this one.
  if (!coWriter) document.addEventListener("visibilitychange", () => { if (document.visibilityState === "visible") context.areas.check().catch(() => {}); });
  // A change that alters what the site uses (naming a trade, say) shows its screens without a reload.
  context.refreshMeta = async () => {
    try {
      Object.assign(meta, await api.get("meta"));
      repaintAreas();
    } catch {
      // The next start reads it again.
    }
  };

  const undoSlot = h("div", { class: "studio-undo", "aria-live": "polite" });
  const screenHost = h("div");
  const content = h("main", { class: "studio-screen", id: "studio-main" }, undoSlot, screenHost);
  const actions = h("div", { class: "studio-actions", slot: "actions" });
  const find = h("action-button", { variant: "ghost", "aria-keyshortcuts": isMac ? "Meta+K" : "Control+K", onClick: () => openPalette() },
    "Find", h("span", { class: "studio-key", "aria-hidden": "true", text: isMac ? "⌘K" : "Ctrl K" }));
  const shell = h("dashboard-shell", {
    class: "studio-shell",
    product: siteName,
    heading: "",
    nav: NAV,
    current: "home",
    user: api.user,
    menu: accountMenu(meta, jobs),
    onMenuselect: (event) => account(event.detail),
  }, h("div", { slot: "actions", class: "studio-actions-wrap" }, actions, find), content);

  const palette = h("command-palette", { label: "Find", placeholder: "Find a post or something to do…", onSelect: (event) => runCommand(event.detail) });
  palette.addEventListener("openchange", (event) => { if (event.detail) refreshPalette(); });
  root.replaceChildren(shell, palette, h("toast-region", { position: globalThis.matchMedia?.("(max-width: 40rem)").matches ? "top-center" : "bottom-center", label: "Messages" }));

  // Signing in again: a dialog over the screen, so her words stay where they are.
  api.onSignedOut = () => new Promise((resolve, reject) => {
    let dialog = null;
    const was = document.activeElement;
    const back = () => setTimeout(() => was?.isConnected && was.focus?.(), 0);
    signInForm(api, {
      heading: "",
      intro: say("common.signedOut"),
      again: true,
      onDone: () => { dialog.open = false; dialog.remove(); back(); resolve(); },
    }).then((form) => {
      dialog = h("modal-dialog", { label: "Sign in again", class: "studio-signin-dialog" }, h("span", { slot: "heading", text: "Sign in again" }), form);
      dialog.addEventListener("openchange", (event) => {
        if (!event.detail && dialog.isConnected) { dialog.remove(); back(); reject(new ApiError("Not saved: you're signed out. Your words are still here.", 401, { signedOut: true })); }
      });
      document.body.append(dialog);
      dialog.open = true;
    });
  });

  function account(choice) {
    if (choice === "site") open(meta.siteUrl || "/", "_blank", "noopener");
    if (choice === "business") router.go("#/business");
    if (choice === "notifications") router.go("#/notifications");
    if (choice === "helper") router.go("#/helper");
    if (choice === "start") router.go("#/start");
    if (choice === "what-you-use") router.go("#/what-you-use");
    if (choice === "home-screen") router.go("#/notifications?sheet=home-screen");
    if (choice === "new-job") router.go("#/new-job");
    if (choice === "send-jobs") jobs.sendNow();
    if (choice === "signout") signOut();
  }

  async function signOut() {
    if (!(await router.current()?.leave?.() ?? true)) return;
    // R9: writing kept only on this phone (an open rough draft, unsaved polish) goes with the
    // sign-out, so it asks first. The old Admin cleared it without a word.
    // R9b: and a recorded story that hasn't been turned into words yet.
    const recording = await hasRecording(api.user).catch(() => false);
    if (recording || voiceCopiesAtRisk(() => globalThis.localStorage, api.user)) {
      const choice = await ask({ heading: recording ? say("start.signOutRecording") : say("voice.signOutAsk"), text: say("voice.signOutText"),
        choices: [{ label: say("voice.signOutGo"), value: "go", variant: "secondary" }, { label: say("voice.signOutStay"), value: "stay" }], focus: 1 });
      if (choice !== "go") return;
    }
    clearVoiceCopies();
    await clearRecordings().catch(() => {});
    context.undo?.forget();
    // Signed out is signed out, with or without a signal: Studio doesn't open as her from its copy.
    try { localStorage.removeItem("studio:last-start"); } catch { /* nothing kept */ }
    await api.signOut();
    location.hash = "#/";
    location.reload();
  }

  let paletteScreen = [];
  function installItem() {
    const label = menuLabel(herePhone({ navigator, window: globalThis }), installPrompt.has());
    return label ? [{ id: "home-screen", label, group: "Do", href: "#/notifications?sheet=home-screen" }] : [];
  }
  const base = () => (coWriter ? [
    ...NAV.map((item) => ({ id: `go-${item.id}`, label: item.label, group: "Go to", href: item.href })),
    { id: "signout", label: "Sign out", group: "Do" },
  ] : [
    ...NAV.map((item) => ({ id: `go-${item.id}`, label: item.label, group: "Go to", href: item.href })),
    { id: "write-recipe", label: "Write a new recipe", group: "Do", href: "#/write/new/recipe" },
    { id: "put-up", label: "Put a look up now", group: "Do", href: "#/decorations?do=putup" },
    { id: "write-story", label: "Write a new story", group: "Do", href: "#/write/new/story" },
    { id: "write-decision", label: "Write a new decision record", group: "Do", href: "#/write/new/decision" },
    { id: "go-people", label: "People", group: "Go to", href: "#/people" },
    { id: "go-business", label: "Business facts", group: "Go to", href: "#/business" },
    // R8: on a post, Write lists its own "Writing helper" (the sheet) first; anywhere else, the screen.
    { id: "go-helper", label: say("helper.name"), group: "Go to", href: "#/helper" },
    { id: "go-helper-setup", label: say("helper.findSetup"), group: "Do", href: "#/helper?setup=1" },
    // R9: Your writing voice and Describe a new look, by name.
    { id: "go-voice", label: say("voice.findHub"), group: "Go to", href: "#/voice" },
    { id: "go-voice-write", label: say("voice.findWrite"), group: "Do", href: "#/voice/write" },
    { id: "go-voice-guide", label: say("voice.findGuide"), group: "Go to", href: "#/voice/guide" },
    { id: "go-design", label: say("design.findDesign"), group: "Do", href: "#/look/design" },
    // R9b: Getting started, and its stories by name (`again`: a finished run starts a new one).
    { id: "go-start", label: say("start.menu"), group: "Do", href: "#/start" },
    { id: "go-start-stories", label: say("start.findStories"), group: "Do", href: "#/start/stories?again=1" },
    // R11: research by name on a site that uses it; the developer's door everywhere.
    ...researchFind(meta),
    // R14a: Writing together by name, whether or not it is in the navigation yet.
    { id: "go-together", label: say("together.nav"), group: "Go to", href: "#/together" },
    ...(meta.together?.canStart ? [{ id: "together-new", label: say("together.startButton"), group: "Do", href: "#/together/new" }] : []),
    { id: "site", label: "View my site", group: "Do" },
    ...(meta.push ? [
      { id: "go-notifications", label: "Notifications", group: "Go to", href: "#/notifications" },
      { id: "notifications-here", label: "Turn on notifications here", group: "Do", href: "#/notifications" },
      { id: "notifications-test", label: "Send a test notification", group: "Do", href: "#/notifications" },
    ] : []),
    { id: "rebuild-all", label: "Rebuild the site now", group: "Do" },
    // ONB1: what this login sees; each part tucked away can be turned on from here in one step.
    { id: "go-what-you-use", label: say("area.findUse"), group: "Go to", href: "#/what-you-use" },
    { id: "go-welcome", label: say("area.findAskAgain"), group: "Do", href: "#/welcome" },
    { id: "go-stories", label: say("stories.menu"), group: "Go to", href: "#/stories" },
    ...hiddenAreas(meta).map((id) => ({ id: `turn-on:${id}`, label: say("area.findTurnOn", { area: areaName(id) }), group: "Do" })),
    { id: "signout", label: "Sign out", group: "Do" },
  ].filter((item) => paletteItemVisible(meta, item)));
  // The screen's own items first; a shell item with the same words isn't listed twice.
  const withBase = (screenItems) => { const BASE = base(); return [...screenItems, ...BASE.filter((b) => !screenItems.some((s) => s.label === b.label)), ...installItem()]; };
  async function refreshPalette() {
    let items = [];
    try {
      if (!coWriter) items = await posts.list();
    } catch {
      // The palette still offers everything else.
    }
    palette.items = [
      ...(context.undo?.has() ? [{ id: "undo", label: "Undo the delete", group: "Do" }] : []),
      ...(jobs.entries().length ? [{ id: "send-jobs", label: "Send waiting jobs now", group: "Do" }] : []),
      ...withBase(router.current()?.palette || paletteScreen),
      ...items.filter((p) => p.status !== "error").map((p) => ({
        id: `post:${p.path}`, label: p.title || p.path, group: "Posts", href: `#/write/${encodeURIComponent(p.path)}`,
        hint: p.status === "draft" ? "Draft" : p.status === "scheduled" ? `Scheduled ${sayListDate(p.date)}` : "Published",
      })),
    ];
  }
  function openPalette() {
    palette.open = true; // openchange refreshes the posts
  }

  // Keys that work anywhere in Studio (command-palette handles Ctrl/⌘ K itself): Save, Publish. Save never falls through to the
  // browser's "Save page", even when nothing on this screen can be saved.
  document.addEventListener("keydown", (event) => {
    if (!(event.ctrlKey || event.metaKey) || event.altKey) return;
    const key = event.key.toLowerCase();
    if (key !== "s" && key !== "enter") return;
    const screen = router.current();
    const id = key === "s" ? "save" : "publish";
    if (key === "s") event.preventDefault();
    if (!(screen?.palette?.some((item) => item.id === id) || screen?.keys?.includes(id)) || palette.open || document.querySelector("modal-dialog[open]")) return;
    event.preventDefault();
    screen.command(id);
  });
  function runCommand(id) {
    if (id === "site") account("site");
    else if (id === "signout") signOut();
    else if (id === "send-jobs" && !router.current()?.palette?.some((item) => item.id === "send-jobs")) jobs.sendNow();
    else if (id === "undo") context.undo?.restore();
    else if (id.startsWith("turn-on:")) turnOn(id.slice("turn-on:".length));
    else if (id === "rebuild-all") {
      api.post("rebuild", {}).then(
        () => toast("Your site is up to date."),
        (error) => toast(`Your site couldn't be updated. Your work is saved. (${error.status || "no connection"}: ${error.message || ""})`, { variant: "warning", duration: 0 }),
      );
    }
    else router.current()?.command?.(id);
  }

  const router = createRouter({
    // Whether a screen applies is asked as it opens, so a refreshed meta counts at once.
    screens: Object.fromEntries(SCREENS.map((s) => [s.name, (route) => (coWriter && !s.coWriter
      ? SCREENS.find((t) => t.coWriter).create(context, { name: "together", arg: "", query: {} })
      // ONB1: a part this login tucked away says so, and offers to turn it on.
      : !areaVisible(meta, areaOfRoute(route)) ? createTurnedOff(context, areaOfRoute(route))
        : !s.when || s.when(meta) ? s.create(context, route) : SCREENS[0].create(context, { name: "home", arg: "", query: {} }))])),
    async onShow(screen, route) {
      shell.current = coWriter ? "together" : AREA[route.name] || "home";
      shell.classList.toggle("studio-focus", FOCUS.has(route.name));
      // Jobs kept on this phone (by the old Admin in another tab, say) show as soon as any screen
      // opens; trying again after "no signal" only while New job or Home is in view.
      if (!jobs.available()) jobs.start().catch(() => {});
      jobs.watch(route.name === "new-job" || route.name === "home");
      shell.heading = screen.title;
      document.title = `${screen.title} · ${siteName}`;
      screenHost.replaceChildren(screen.element);
      actions.replaceChildren(...(screen.actions || []));
      paletteScreen = screen.palette || [];
      palette.items = withBase(paletteScreen);
      await screen.load?.();
      if (context.undo?.takeFocus()) return;
      if (screen.focus) screen.focus();
      else content.querySelector("h1, h2")?.focus?.();
    },
  });
  context.replaceRoute = (hash) => router.replace(hash);
  shellReady = true;
  // A turned-off page that was just turned on opens what was asked for.
  context.reopen = (hash) => router.go(hash);
  // The browser offering to install changes what the account menu says.
  addEventListener("beforeinstallprompt", () => setTimeout(() => { shell.menu = accountMenu(meta, jobs); }, 0));
  addEventListener("appinstalled", () => { shell.menu = accountMenu(meta, jobs); toast("Added."); });
  // A job sent from any screen says so, with the way to finish it; one another window sent is quiet.
  let anyWaiting = false;
  jobs.subscribe((event) => {
    if (event.type === "sent" && !event.quiet) toast(sentWords(event.title), { action: { label: "Finish it", href: `#/write/${encodeURIComponent(event.path)}` } });
    if (anyWaiting !== jobs.entries().length > 0) {
      anyWaiting = !anyWaiting;
      shell.menu = accountMenu(meta, jobs);
    }
  });
  jobs.start().catch(() => {});
  // The blog's one worker (it only shows notifications, so registering early is harmless), and a
  // tapped notification asking this window to move: through the router, so the leave-guard asks.
  registerWorker(navigator, globalThis)?.catch(() => {});
  navigator.serviceWorker?.addEventListener("message", (event) => {
    const hash = event.data?.type === "open" && typeof event.data.hash === "string" ? event.data.hash : "";
    if (/^#\/[^\s]*$/.test(hash) && hash.length <= 500) router.go(hash);
  });
  navigator.serviceWorker?.startMessages?.();
  context.undo = await createUndo({ api, posts, slot: undoSlot, onRestored: () => router.current()?.reload?.() });
  context.setTitle = (title) => { shell.heading = title; document.title = `${title} · ${siteName}`; };
  context.setActions = (nodes) => actions.replaceChildren(...nodes);
  context.toast = toast;
  context.route = () => parseRoute(location.hash);
  // R9b: Getting started opens by itself only on a fresh load that came to Home, when the server
  // says it is due, and not within 20 hours of Finish later (her record says when). Any other
  // address (a tapped notification, a link, a post) opens as asked, and Home shows the card.
  await openStartIfDue();
  await router.start();

  async function openStartIfDue() {
    const first = parseRoute(location.hash);
    if (startDecision(meta.onboarding, first, Date.now(), { fresh }) !== "open") return;
    let record = null;
    if (meta.onboarding.practice !== true) {
      try {
        record = (await api.get("onboarding")).record;
      } catch {
        return; // Home, with its card.
      }
    }
    if (startDecision(meta.onboarding, first, Date.now(), { fresh, record }) !== "open") return;
    // ONB1: a run begins with About your blog while this login hasn't answered.
    const told = record?.status === "in-progress" && (record.stories || []).length > 0;
    history.replaceState(null, "", asksFirst(meta.areas) && !told ? "#/welcome" : stepRoute(record?.step || meta.onboarding.step));
  }
}

function rememberSiteName(name) {
  try {
    localStorage.setItem("studio:site-name", name);
  } catch {
    // Only the sign-in page's heading uses it.
  }
}
