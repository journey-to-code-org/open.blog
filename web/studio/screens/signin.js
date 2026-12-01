// Sign in: two fields and a button. Used for the first visit and, inside a dialog, when a session
// runs out mid-save (the save finishes once she's back in).
import { h } from "../parts/dom.js";
import { use } from "../zubra.js";
import { say } from "../parts/words.js";

const SAYS = {
  401: "That name and password don't match. Check them and try again.",
  429: "Too many tries. Wait a minute, then try again.",
  0: "Studio can't reach your site. Check it's running, then try again.",
};

/**
 * How sign-in works on this site (ADR 0436): `{ password, from, fromName }`. Where a pass is the
 * only way in, `password` is false and `from` is the place people come in from, if the site
 * names one. Asked before anyone is signed in; a server that can't say takes a name and password.
 */
async function signInWays(api) {
  try {
    const ways = await api.call("GET", "sign-in", { retry: false });
    return { password: ways?.password !== false, from: safeAddress(ways?.from), fromName: String(ways?.fromName || "").trim() };
  } catch {
    return { password: true, from: "", fromName: "" };
  }
}

/** Only a plain https address is ever made a link. */
function safeAddress(value) {
  try {
    const url = new URL(String(value || ""));
    return url.protocol === "https:" ? url.href : "";
  } catch {
    return "";
  }
}

/**
 * What stands in for the form where a pass is the only way in. On the first visit it points to
 * the place to come in from. Signed out mid-work (`again`), that place opens in another tab so
 * her words stay here, and a button carries on once she is back in.
 */
async function comeInFrom(api, ways, { onDone, heading, intro, again }) {
  await use("action-button", "alert-banner");
  const place = ways.fromName || (ways.from ? new URL(ways.from).host : "");
  const problem = h("div", { class: "studio-problem", "aria-live": "assertive" });
  const words = again
    ? (place ? say("signin.signedOutFrom", { place }) : say("signin.signedOutSomewhere"))
    : (place ? say("signin.from", { place }) : say("signin.fromSomewhere"));
  const link = ways.from
    ? h("a", { class: "studio-signin-link", href: ways.from, rel: "noreferrer", ...(again ? { target: "_blank" } : {}) }, say("signin.goTo", { place }))
    : h("p", { class: "studio-help", text: say("common.ask") });
  const back = again ? h("action-button", { type: "button", size: "lg" }, say("signin.imBack")) : null;
  back?.addEventListener("click", async () => {
    back.loading = true;
    try {
      await api.session();
      problem.replaceChildren();
      await onDone?.();
    } catch {
      problem.replaceChildren(h("alert-banner", { variant: "danger", heading: "Not signed in" }, say("signin.notYet")));
    } finally {
      back.loading = false;
    }
  });
  return h("div", { class: "studio-signin-form", role: "group", "aria-label": heading || "Sign in" },
    heading ? h("h1", { class: "studio-title", text: heading }) : null,
    intro && !again ? h("p", { class: "studio-lede", text: intro }) : null,
    h("p", { class: "studio-lede", text: words }),
    problem, link, back);
}

/**
 * The sign-in form; `onDone` runs after a successful sign-in. `again` says she was signed out
 * in the middle of something, so nothing here may take her away from the page.
 */
export async function signInForm(api, { onDone, heading = "Sign in", intro = "", again = false } = {}) {
  const ways = await signInWays(api);
  if (!ways.password) return comeInFrom(api, ways, { onDone, heading, intro, again });
  await use("text-field", "action-button", "alert-banner");
  const problem = h("div", { class: "studio-problem", "aria-live": "assertive" });
  const name = h("text-field", { label: "Your name", name: "username", autocomplete: "username", required: true });
  const password = h("text-field", { label: "Password", name: "password", type: "password", autocomplete: "current-password", required: true });
  const button = h("action-button", { type: "submit", size: "lg" }, "Sign in");
  const form = h("form", { class: "studio-signin-form", "aria-label": heading || "Sign in", novalidate: true },
    heading ? h("h1", { class: "studio-title", text: heading }) : null,
    intro ? h("p", { class: "studio-lede", text: intro }) : null,
    problem, name, password, button,
    h("p", { class: "studio-help", text: `Forgot it? ${say("common.ask")}` }),
  );
  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const username = String(name.value || "").trim();
    if (!username || !password.value) {
      problem.replaceChildren(h("alert-banner", { variant: "danger", heading: "Fill in both boxes" }, "Your name and your password are both needed."));
      (username ? password : name).querySelector("input")?.focus();
      return;
    }
    button.loading = true;
    try {
      await api.signIn(username, password.value);
      problem.replaceChildren();
      await onDone?.();
    } catch (error) {
      const words = SAYS[error.status] || error.message;
      problem.replaceChildren(h("alert-banner", { variant: "danger", heading: "Not signed in" }, words));
      password.value = "";
      password.querySelector("input")?.focus();
    } finally {
      button.loading = false;
    }
  });
  return form;
}

/** The whole-page sign-in; resolves once signed in. */
export function showSignIn(root, api, options = {}) {
  return new Promise((resolve) => {
    signInForm(api, { ...options, onDone: resolve }).then((form) => {
      const site = rememberedSiteName();
      document.title = site ? `Sign in · ${site}` : "Sign in";
      root.replaceChildren(h("main", { class: "studio-signin" },
        h("p", { class: "studio-brand", text: site || "Your site" }),
        form));
      (form.querySelector("input") || form.querySelector("a"))?.focus();
    });
  });
}

function rememberedSiteName() {
  try {
    return localStorage.getItem("studio:site-name") || "";
  } catch {
    return "";
  }
}
