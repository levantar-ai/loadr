// For `loadr record --browser`: follows what someone does in a browser and writes the
// script that does the same. Locators are chosen with the code that later finds them.
"use strict";
const { pageLibrary } = exports;

// ----- inside the page ------------------------------------------------------------------
// The steps to an element: what a person would call it, if that finds it and nothing else.
const locatorOf = ({ select, implicit, nameOf, clean }) => (el) => {
  const wanted = (text) => {
    const value = clean(text);
    return value && value.length <= 80 ? { text: value, exact: true } : undefined;
  };
  const attribute = (name) => {
    const value = wanted(el.getAttribute(name));
    return value && ["attribute", { name, value }];
  };
  const steady = (id) => id && !/\d{3}|[:>]/.test(id) && `#${CSS.escape(id)}`;
  // What is in it changes while someone types.
  const typed = el.isContentEditable || /^(input|select|textarea)$/.test(el.localName);
  const role =
    el.getAttribute("role")?.trim().split(/\s+/)[0] ||
    Object.keys(implicit).find((role) => role !== "generic" && implicit[role] && el.matches(implicit[role]));
  // Others have names too, but nobody thinks of a "paragraph" by its role.
  const known = /^(button|link|heading|img|tab|option|switch|slider|radio|(check|text|search|combo|list)box|spinbutton|menuitem.*)$/;
  const name = known.test(role) && !el.isContentEditable && wanted(nameOf(el));
  const label = wanted(el.labels?.[0]?.textContent ?? el.getAttribute("aria-label"));
  const text = !typed && wanted(el.textContent);
  const id = steady(el.id);
  const field = typed && el.getAttribute("name");
  const candidates = [
    attribute("data-testid"),
    name && ["role", { role, name }],
    label && ["label", label],
    attribute("placeholder"),
    attribute("alt"),
    attribute("title"),
    text && ["text", text],
    id && ["css", id],
    field && ["css", `${el.localName}[name="${CSS.escape(field)}"]`],
  ];
  let near;
  for (const step of candidates.filter(Boolean)) {
    const found = select(null, [step]);
    if (found.length === 1 && found[0] === el) return [step];
    if (found.includes(el)) near ??= [step, ["nth", found.indexOf(el)]];
  }
  if (near) return near;
  const path = [];
  for (let node = el; node; node = node.parentElement) {
    if (node !== el && steady(node.id)) {
      path.unshift(steady(node.id));
      break;
    }
    const same = [...(node.parentNode?.children ?? [])].filter((it) => it.localName === node.localName);
    path.unshift(node.localName + (same.length > 1 ? `:nth-of-type(${same.indexOf(node) + 1})` : ""));
  }
  const step = ["css", path.join(" > ")];
  const found = select(null, [step]);
  return found.length > 1 ? [step, ["nth", found.indexOf(el)]] : [step];
};

const watch = (locate, { visible, toggles }) => {
  if (globalThis.__loadr_watched) return;
  Object.defineProperty(globalThis, "__loadr_watched", { value: true });
  const say = (action, el, value) =>
    globalThis.__loadr_step?.(JSON.stringify({ action, value, steps: el && locate(el) }));
  // Also after a click on "show password" has made another kind of field of it.
  const secrets = new WeakSet();
  const secret = "input[type=password], input[autocomplete*=password]";
  const on = (type, handle) =>
    addEventListener(
      type,
      (event) => {
        const [target] = event.composedPath();
        if (!event.isTrusted || !target?.closest) return;
        for (const el of target.getRootNode().querySelectorAll(secret)) secrets.add(el);
        handle?.(target, event);
      },
      { capture: true }
    );
  const active = `a[href], button, summary, select, input, textarea, [contenteditable], [onclick],
    [role=button], [role=link], [role=tab], [role=menuitem], [role=menuitemcheckbox],
    [role=menuitemradio], [role=option], [role=checkbox], [role=radio], [role=switch], [data-testid]`;
  let entered = -Infinity;
  on("pointerdown");
  on("click", (target, event) => {
    const el = target.closest(active) ?? target;
    const labelled = target.closest("label")?.control;
    // The field that it belongs to gets a click of its own.
    if (labelled && labelled !== el && !el.matches("a[href], button")) return;
    // "change" says more.
    if (toggles(el) || el.type === "file" || /^(select|option)$/.test(el.localName)) return;
    // Enter in a form also "clicks" its button.
    if (event.detail === 0 && performance.now() - entered < 200) return;
    say("click", el);
  });
  on("dblclick", (target) => say("dblclick", target.closest(active) ?? target));
  on("input", (target) => {
    if (toggles(target) || target.type === "file" || target.localName === "select") return;
    if (secrets.has(target)) return say("password", target);
    const el = target.closest("input, textarea, [contenteditable]");
    if (el) say("fill", el, el.isContentEditable ? el.innerText : el.value);
  });
  on("change", (el) => {
    if (el.type === "file") {
      return say("files", el, [...el.files].map(({ name, type }) => [name, type]));
    }
    if (el.localName === "select") {
      return say("select", el, [...el.selectedOptions].map((option) => option.value));
    }
    if (!toggles(el)) return;
    // Pages that draw boxes of their own hide the real one.
    if (!visible(el) && el.labels[0]) say("click", el.labels[0]);
    else say(el.checked ? "check" : "uncheck", el);
  });
  on("keydown", (el, { key }) => {
    if (key === "Escape") return say("key", undefined, key);
    const lines = "input:not([type=button], [type=submit], [type=reset], [type=image], [type=number])";
    if (!/^(Enter|ArrowUp|ArrowDown)$/.test(key) || !el.matches(lines) || toggles(el)) return;
    if (key === "Enter") entered = performance.now();
    say("press", el, key);
  });
};
const inPage = (call) => `(library) => { const locate = (${locatorOf})(library); return ${call}; }`;
const watching = `(${inPage(`(${watch})(locate, library)`)})((${pageLibrary})().parts)`;
const locating = `(el) => (${inPage("locate(el)")})((${pageLibrary})().parts)`;

// ----- the script -----------------------------------------------------------------------
// Everything from the page goes through this: it could say anything.
const quote = (value) => JSON.stringify(value ?? "");
// A directory of its own, or a page could name a file next to the script and get it.
const upload = (name) => `./uploads/${String(name).replace(/[\\/:\0-\x1f]|^\.+/g, "_")}`;
const exactly = ({ text }) => `${quote(text)}, { exact: true }`;
const finders = {
  __proto__: null,
  role: ({ role, name }) => `getByRole(${quote(role)}, { name: ${quote(name.text)}, exact: true })`,
  label: (text) => `getByLabel(${exactly(text)})`,
  text: (text) => `getByText(${exactly(text)})`,
  css: (selector) => `locator(${quote(selector)})`,
  nth: (n) => (n ? `nth(${Number(n)})` : "first()"),
  attribute: ({ name, value }) =>
    ({
      "data-testid": `getByTestId(${quote(value.text)})`,
      placeholder: `getByPlaceholder(${exactly(value)})`,
      alt: `getByAltText(${exactly(value)})`,
      title: `getByTitle(${exactly(value)})`,
    })[name],
};
const actions = {
  __proto__: null,
  click: () => "click()",
  dblclick: () => "dblclick()",
  check: () => "check()",
  uncheck: () => "uncheck()",
  fill: (text) => `fill(${quote(text)})`,
  password: () => "fill(__ENV.PASSWORD)",
  select: (values) => `selectOption(${quote(values.length === 1 ? values[0] : values)})`,
  press: (key) => `press(${quote(key)})`,
  files: (files) => `setInputFiles([${files.map(([name]) => `file(${quote(name)})`).join(", ")}])`,
};

const codeOf = (steps, viewport) => {
  const files = new Map(steps.flatMap(({ action, value }) => (action === "files" ? value : [])));
  const lines = steps.map(({ page, statement, code, moved, popup }) => {
    if (statement) return statement;
    const waits = [
      popup && "context.waitForEvent('page')",
      moved && `${page}.waitForNavigation()`,
    ].filter(Boolean);
    if (!waits.length) return `await ${code};`;
    const parts = [...waits, code].join(",\n      ");
    return `${popup ? `const [${popup}] = ` : ""}await Promise.all([\n      ${parts},\n    ]);`;
  });
  const secret = steps.some(({ action }) => action === "password");
  return [
    "// Recorded with `loadr record --browser`.",
    ...(secret ? ["// Passwords are not recorded: run it with `-e PASSWORD=...`."] : []),
    "import { browser } from 'loadr/browser';",
    "",
    "export const options = {",
    "  vus: 1,",
    "  iterations: 1,",
    "  thresholds: { vu_exceptions: ['count==0'] },",
    "};",
    ...(files.size
      ? [
          "",
          "// Put these files into the directory `uploads`, next to this script.",
          "const files = {",
          ...[...files].map(
            ([name, type]) => `  ${quote(name)}: { mimeType: ${quote(type)}, buffer: open(${quote(upload(name))}, 'b') },`
          ),
          "};",
          "const file = (name) => ({ name, ...files[name] });",
        ]
      : []),
    "",
    "export default async function () {",
    `  const context = await browser.newContext({ viewport: ${quote(viewport)} });`,
    "  try {",
    ...lines.map((line) => `    ${line}`),
    "  } finally {",
    "    await context.close();",
    "  }",
    "}",
    "",
  ].join("\n");
};

// ----- following along ------------------------------------------------------------------
// How long after an action a navigation counts as caused by it, in ms.
const CAUSED = 5000;

// Follows the pages of `context`. `say` gets the whole script after every step.
module.exports = (context, say) => {
  const steps = [];
  let pages = 0;
  let viewport;
  const add = (step) => {
    steps.push({ at: Date.now(), ...step });
    say(codeOf(steps, viewport));
  };
  const change = (step, more) => {
    Object.assign(step, more);
    say(codeOf(steps, viewport));
  };
  // The last thing someone did, if that was a moment ago.
  const cause = (page) => {
    const last = steps.at(-1);
    const fits = last?.action && (!page || last.page === page) && Date.now() - last.at < CAUSED;
    return fits ? last : undefined;
  };

  const onAction = (page, chain, { action, value }) => {
    if (action === "key") {
      return add({ page, action, code: `${page}.keyboard.press(${quote(value)})` });
    }
    const code = `${chain}.${actions[action](value)}`;
    const before = () => steps.at(-1)?.chain === chain && steps.at(-1).action;
    if (/^(fill|password)$/.test(action)) {
      // One for all its letters, which also clicks into the field.
      while (before() === action || before() === "click") steps.pop();
    } else if (action === "dblclick") {
      while (before() === "click") steps.pop();
    }
    add({ page, chain, action, value, code });
  };

  context.on("page", (page) => {
    const name = pages++ ? `page${pages}` : "page";
    const opener = name !== "page" && cause();
    if (opener) change(opener, { popup: name });
    else add({ page: name, statement: `const ${name} = await context.newPage();` });

    const chainOf = async (frame, found) => {
      const calls = found.map(([kind, value]) => finders[kind](value));
      if (!frame.parent) return [name, ...calls].join(".");
      const { backendNodeId } = await page.send("DOM.getFrameOwner", { frameId: frame.id });
      const { object } = await page.send("DOM.resolveNode", {
        backendNodeId,
        executionContextId: frame.parent.contextId,
      });
      const outer = await frame.parent.run(locating, [frame.parent.handle(object)]);
      return [await chainOf(frame.parent, outer), "contentFrame()", ...calls].join(".");
    };
    let at;
    const visited = [];
    // Nothing if it fails, as it may while the page changes.
    const entry = async () => {
      const found = await page.send("Page.getNavigationHistory").catch(() => {});
      return found && { ...found.entries[found.currentIndex], entries: found.entries };
    };
    const plain = (url) => url?.split("#")[0];
    let shown;
    const onMove = async (address, document, asked) => {
      let now = await asked;
      // Pages also change their own address, often and in the same entry.
      const same = document === shown;
      shown = document;
      const fits = () =>
        now &&
        plain(now.url) === plain(address) &&
        (same || now.id !== at || now.transitionType === "reload");
      // Chrome tells of a page a moment before it is in its history.
      for (let i = 0; i < 20 && !fits(); i++) {
        await new Promise((resolve) => setTimeout(resolve, 50));
        now = await entry();
      }
      if (!now) return;
      const { id, url, userTypedURL, transitionType, entries } = now;
      const [before, known] = [visited.indexOf(at), visited.indexOf(id)];
      visited.splice(0, Infinity, ...entries.map((entry) => entry.id));
      const again = id === at;
      at = id;
      if (/^about:blank/.test(url)) return;
      const step = (code) => add({ page: name, code: `${name}.${code}` });
      const typed = /^(typed|generated|auto_bookmark|keyword)$/.test(transitionType);
      if (typed && !again && known < 0) return step(`goto(${quote(userTypedURL || url)})`);
      const action = cause(name);
      if (action && !action.moved) return change(action, { moved: true });
      if (again) return transitionType === "reload" && step("reload()");
      if (known >= 0) step(known < before ? "goBack()" : "goForward()");
    };

    // One after the other, in the order in which they happened.
    let queue = Promise.resolve();
    const next = (handle) => {
      // What fails here is about a page that has gone.
      queue = queue.then(handle).catch(() => {});
    };
    page.on("step", ({ frame, payload }) => {
      const { steps: found, ...step } = JSON.parse(payload);
      next(async () => onAction(name, await chainOf(frame, found ?? []), step));
    });
    page.on("framenavigated", (frame) => {
      if (frame.parent) return;
      // Asked for now: when it is its turn, the page may be somewhere else already.
      const asked = entry();
      const [address, document] = [frame.url(), frame.document];
      next(() => onMove(address, document, asked));
    });
    page.on("close", () => {
      if (context.pages().length) add({ page: name, code: `${name}.close()` });
    });
    // Not one after the other: the page may be about to go somewhere. In a world of its
    // own, where the page's scripts cannot make up steps.
    const world = "loadr recorder";
    const setup = [
      page.send("Runtime.addBinding", { name: "__loadr_step", executionContextName: world }),
      page.send("Page.addScriptToEvaluateOnNewDocument", {
        source: watching,
        worldName: world,
        runImmediately: true,
      }),
    ];
    for (const part of setup) next(() => part);
    next(async () => {
      viewport ??= await page.evaluate(() => ({ width: innerWidth, height: innerHeight }));
    });
  });
};
