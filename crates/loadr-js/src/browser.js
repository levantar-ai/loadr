// 'loadr/browser': pages of a real Chrome, over its DevTools protocol. Rust
// (`loadr-browser/src/script.rs`) runs Chrome and decides which commands are
// allowed; everything else is here. Compiled when a script first asks for it.
"use strict";
const { connect, milliseconds, publicPart } = exports;

const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const timeoutError = (message) => Object.assign(new Error(message), { name: "TimeoutError" });
const quietly = (promise) => void promise.catch(() => {});
const TIMEOUT = 30_000;

// ----- inside the page ----------------------------------------------------------------
// Runs in Chrome, once per document: finds elements and acts on them. Called with
// `Frame.call(name, ...)`.
const pageLibrary = () => {
  const later = setTimeout;
  const wait = (ms) => new Promise((resolve) => later(resolve, ms));
  const clean = (text) => (text ?? "").replace(/\s+/g, " ").trim();
  const matches = (wanted, text) => {
    if (wanted.source !== undefined) return new RegExp(wanted.source, wanted.flags).test(clean(text));
    const [found, want] = [clean(text), clean(wanted.text)];
    return wanted.exact ? found === want : found.toLowerCase().includes(want.toLowerCase());
  };
  const parent = (node) => node.parentElement ?? node.getRootNode().host;
  const within = (node, el) => {
    while (node && node !== el) node = parent(node);
    return !!node;
  };

  // Elements in open shadow roots count too.
  const everything = (root) => {
    const found = [];
    const visit = (scope) => {
      for (const el of scope.querySelectorAll("*")) {
        found.push(el);
        if (el.shadowRoot) visit(el.shadowRoot);
      }
    };
    if (root.shadowRoot) visit(root.shadowRoot);
    visit(root);
    return found;
  };
  const css = (root, selector) => {
    const found = [...root.querySelectorAll(selector)];
    if (found.length) return found;
    const shadows = everything(root).filter((el) => el.shadowRoot);
    if (root.shadowRoot) shadows.push(root);
    return shadows.flatMap((el) => [...el.shadowRoot.querySelectorAll(selector)]);
  };

  const visible = (el) => {
    const box = el.getBoundingClientRect();
    return box.width > 0 && box.height > 0 && getComputedStyle(el).visibility === "visible";
  };
  const enabled = (el) => !el.matches(":disabled") && !el.closest("[aria-disabled=true]");
  const toggles = (el) => el.localName === "input" && /^(checkbox|radio)$/.test(el.type);
  const checked = (el) => (toggles(el) ? el.checked : el.getAttribute("aria-checked") === "true");
  const states = {
    visible,
    enabled,
    checked,
    hidden: (el) => !visible(el),
    disabled: (el) => !enabled(el),
    editable: (el) => enabled(el) && !el.readOnly && el.getAttribute("aria-readonly") !== "true",
  };

  // Roles that elements have by themselves (HTML Accessibility API Mappings).
  const inputs = (...types) => types.map((type) => `input[type=${type}]`).join();
  const implicit = {
    alert: "", alertdialog: "", application: "", feed: "", log: "", marquee: "", menu: "", menubar: "",
    menuitem: "", menuitemcheckbox: "", menuitemradio: "", none: "", presentation: "", scrollbar: "",
    switch: "", tab: "", tablist: "", tabpanel: "", timer: "", toolbar: "", tooltip: "", tree: "",
    treegrid: "", treeitem: "", grid: "",
    article: "article",
    banner: "header:not(article *, aside *, main *, nav *, section *)",
    blockquote: "blockquote",
    button: `button, summary, ${inputs("button", "submit", "reset", "image")}`,
    caption: "caption",
    cell: "td",
    checkbox: inputs("checkbox"),
    code: "code",
    columnheader: "th:not([scope=row])",
    combobox: "select:not([multiple], [size]), input[list]",
    complementary: "aside",
    contentinfo: "footer:not(article *, aside *, main *, nav *, section *)",
    definition: "dd",
    deletion: "del",
    dialog: "dialog",
    document: "html",
    emphasis: "em",
    figure: "figure",
    form: "form",
    generic: "div, span",
    gridcell: "",
    group: "fieldset, details, optgroup",
    heading: "h1, h2, h3, h4, h5, h6",
    img: 'img:not([alt=""]), svg[aria-label]',
    insertion: "ins",
    link: "a[href], area[href]",
    list: "ul, ol, menu",
    listbox: "select[multiple], select[size], datalist",
    listitem: "li",
    main: "main",
    math: "math",
    meter: "meter",
    navigation: "nav",
    option: "option",
    paragraph: "p",
    progressbar: "progress",
    radio: inputs("radio"),
    radiogroup: "",
    region: "section[aria-label], section[aria-labelledby]",
    row: "tr",
    rowgroup: "tbody, thead, tfoot",
    rowheader: "th[scope=row]",
    search: "search",
    searchbox: "input[type=search]:not([list])",
    separator: "hr",
    slider: inputs("range"),
    spinbutton: inputs("number"),
    status: "output",
    strong: "strong",
    subscript: "sub",
    superscript: "sup",
    table: "table",
    term: "dfn, dt",
    textbox: `textarea, input:not([type], [list]), ${["text", "email", "tel", "url"]
      .map((type) => `input[type=${type}]:not([list])`)
      .join()}`,
    time: "time",
  };
  const byIds = (el, attribute) =>
    (el.getAttribute(attribute) ?? "")
      .split(/\s+/)
      .map((id) => id && el.getRootNode().getElementById?.(id)?.textContent)
      .filter(Boolean)
      .join(" ");
  // What assistive technology calls the element.
  const nameOf = (el) => {
    const pictures = (el) =>
      [...el.childNodes]
        .map((node) => {
          if (node.nodeType === 3) return node.data;
          if (node.nodeType !== 1 || node.getAttribute("aria-hidden") === "true") return "";
          return node.getAttribute("aria-label") || node.getAttribute("alt") || pictures(node);
        })
        .join("");
    const labels = [...(el.labels ?? [])].map((label) => label.textContent).join(" ");
    return clean(
      byIds(el, "aria-labelledby") ||
        el.getAttribute("aria-label") ||
        labels ||
        el.getAttribute("alt") ||
        (el.localName === "input" && /^(button|submit|reset)$/.test(el.type) && (el.value || el.type)) ||
        (/^(fieldset|table|figure)$/.test(el.localName)
          ? el.querySelector("legend, caption, figcaption")?.textContent
          : !/^(input|select|textarea)$/.test(el.localName) && pictures(el)) ||
        el.getAttribute("title") ||
        el.getAttribute("placeholder")
    );
  };
  const level = (el) =>
    Number(el.getAttribute("aria-level") ?? /^h([1-6])$/.exec(el.localName)?.[1] ?? 0);
  const roleStates = {
    checked: (el, want) => checked(el) === want,
    disabled: (el, want) => enabled(el) !== want,
    expanded: (el, want) => {
      const open = el.parentElement?.localName === "details" && el.parentElement.open;
      return (el.getAttribute("aria-expanded") ?? String(open)) === String(want);
    },
    level: (el, want) => level(el) === want,
    pressed: (el, want) => (el.getAttribute("aria-pressed") === "true") === want,
    selected: (el, want) => (el.selected ?? el.getAttribute("aria-selected") === "true") === want,
    name: (el, want) => matches(want, nameOf(el)),
  };

  const finders = {
    css,
    xpath: (root, path) => {
      const found = document.evaluate(path, root, null, 7, null);
      const nodes = Array.from({ length: found.snapshotLength }, (_, i) => found.snapshotItem(i));
      return nodes.filter((node) => node.nodeType === 1);
    },
    // The innermost elements with this text.
    text: (root, wanted) => {
      const button = (el) => el.localName === "input" && /^(button|submit|reset)$/.test(el.type);
      const silent = /^(script|style|noscript|template|head|title|html)$/;
      const found = everything(root).filter(
        (el) => !silent.test(el.localName) && matches(wanted, button(el) ? el.value : el.textContent)
      );
      const outer = new Set();
      for (const el of found) {
        for (let up = parent(el); up && !outer.has(up); up = parent(up)) outer.add(up);
      }
      return found.filter((el) => !outer.has(el));
    },
    label: (root, wanted) =>
      everything(root).filter((el) => {
        if ([...(el.labels ?? [])].some((label) => matches(wanted, label.textContent))) return true;
        const name = el.getAttribute("aria-label") ?? byIds(el, "aria-labelledby");
        return name !== "" && matches(wanted, name);
      }),
    attribute: (root, { name, value }) =>
      css(root, `[${CSS.escape(name)}]`).filter((el) => matches(value, el.getAttribute(name))),
    role: (root, { role, includeHidden, ...wanted }) => {
      const own = implicit[role] && `:is(${implicit[role]}):not([role])`;
      const selector = [`[role~="${CSS.escape(role)}"]`, own].filter(Boolean).join();
      const tests = Object.entries(wanted).filter(([, value]) => value !== undefined && value !== null);
      return everything(root).filter(
        (el) =>
          el.matches(selector) &&
          (includeHidden || (visible(el) && !el.closest("[aria-hidden=true]"))) &&
          tests.every(([test, value]) => roleStates[test](el, value))
      );
    },
  };
  const filters = {
    nth: (found, n) => found.slice(n, n + 1 || undefined),
    visible: (found, want) => found.filter((el) => visible(el) === want),
    hasText: (found, wanted) => found.filter((el) => matches(wanted, el.textContent)),
    hasNotText: (found, wanted) => found.filter((el) => !matches(wanted, el.textContent)),
    has: (found, steps) => found.filter((el) => select(el, steps).length > 0),
    hasNot: (found, steps) => found.filter((el) => select(el, steps).length === 0),
  };
  const select = (root, steps) =>
    steps.reduce(
      (found, [kind, value]) =>
        filters[kind]
          ? filters[kind](found, value)
          : [...new Set(found.flatMap((root) => finders[kind](root, value)))],
      [root ?? document]
    );

  const single = (root, steps, strict) => {
    const found = select(root, steps);
    if (strict && found.length > 1) {
      throw new Error(`${found.length} elements match, use first(), nth() or a stricter locator`);
    }
    return found[0];
  };
  const place = (el) => {
    const { x, y, width, height } = el.getBoundingClientRect();
    return [x, y, width, height].join();
  };
  // The element once it is as `needs` says, else a text with what it lacks.
  const find = async (root, steps, { strict, needs = [], timeout }) => {
    const end = performance.now() + timeout;
    for (;;) {
      const el = single(root, steps, strict);
      let lacks = el?.isConnected ? undefined : "there";
      lacks ??= needs.find((state) => state !== "stable" && !states[state](el));
      if (!lacks && needs.includes("stable")) {
        const before = place(el);
        await wait(20);
        if (place(el) !== before) lacks = "standing still";
      }
      if (!lacks) return el;
      if (performance.now() >= end) return lacks;
      await wait(20);
    }
  };

  const readers = {
    textContent: (el) => el.textContent,
    innerText: (el) => el.innerText,
    innerHTML: (el) => el.innerHTML,
    getAttribute: (el, name) => el.getAttribute(name),
    inputValue: (el) => {
      if ("value" in el) return el.value;
      throw new Error("inputValue(): not an input, textarea or select");
    },
    is: (el, state) => states[state](el),
    inViewport: (el, least) =>
      new Promise((done) => {
        const observer = new IntersectionObserver(([{ intersectionRatio: ratio }]) => {
          observer.disconnect();
          done(ratio > 0 && ratio > least - 1e-9);
        });
        observer.observe(el);
      }),
  };

  const changed = (el) => {
    el.dispatchEvent(new InputEvent("input", { bubbles: true, composed: true }));
    el.dispatchEvent(new Event("change", { bubbles: true }));
  };
  // Called with an element that is ready.
  const actions = {
    fill: (el, text) => {
      el.focus();
      if (el.isContentEditable) {
        getSelection().selectAllChildren(el);
        document.execCommand(text ? "insertText" : "delete", false, text);
        return;
      }
      if (!/^(input|textarea)$/.test(el.localName)) {
        throw new Error("fill(): not an input, a textarea or an editable element");
      }
      // Frameworks put a `value` of their own on the element.
      const { set } = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el), "value");
      set.call(el, text);
      if (el.value !== text && !/^(color|range)$/.test(el.type)) {
        throw new Error(`fill(): the field does not take ${JSON.stringify(text)}`);
      }
      changed(el);
    },
    select: (el, wanted) => {
      if (el.localName !== "select") throw new Error("selectOption(): not a select element");
      const options = [...el.options];
      const found = wanted.map((want) => {
        const option = options.find((option, index) =>
          typeof want === "string"
            ? option.value === want || clean(option.label) === want
            : (want.value ?? option.value) === option.value &&
              (want.label ?? clean(option.label)) === clean(option.label) &&
              (want.index ?? index) === index
        );
        if (!option) throw new Error(`selectOption(): no option ${JSON.stringify(want)}`);
        return option;
      });
      const chosen = el.multiple ? found : found.slice(-1);
      for (const option of options) option.selected = chosen.includes(option);
      changed(el);
      return chosen.map((option) => option.value);
    },
    files: (el, files) => {
      if (el.type !== "file") throw new Error("setInputFiles(): not a file input");
      const list = new DataTransfer();
      for (const { name, mimeType, data } of files) {
        const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
        list.items.add(new File([bytes], name, { type: mimeType ?? "" }));
      }
      el.files = list.files;
      changed(el);
    },
    focus: (el) => el.focus(),
    blur: (el) => el.blur(),
    selectText: (el) => (el.select ? el.select() : getSelection().selectAllChildren(el)),
    scroll: (el) => el.scrollIntoViewIfNeeded(true),
    dispatch: (el, { type, init }) => {
      const kinds = {
        MouseEvent: /^(click|dblclick|mouse|contextmenu|auxclick)/,
        KeyboardEvent: /^key/,
        PointerEvent: /^pointer/,
        FocusEvent: /^(focus|blur)/,
        InputEvent: /^(input|beforeinput)$/,
        DragEvent: /^(drag|drop)/,
      };
      const kind = Object.keys(kinds).find((name) => kinds[name].test(type)) ?? "Event";
      el.dispatchEvent(
        new globalThis[kind](type, { bubbles: true, cancelable: true, composed: true, ...init })
      );
    },
    // Where to click: [x, y, x and y of the element], or what is in the way.
    aim: (el, { position, force }) => {
      if (!el.isConnected) return "it left the page";
      el.scrollIntoViewIfNeeded(true);
      const parts = [...el.getClientRects()].filter((box) => box.width > 0 && box.height > 0);
      if (!parts.length) return "it is not visible";
      const [box] = parts;
      const x = position ? box.x + position.x : box.x + box.width / 2;
      const y = position ? box.y + position.y : box.y + box.height / 2;
      let hit = document.elementFromPoint(x, y);
      for (let inner; (inner = hit?.shadowRoot?.elementFromPoint(x, y)) && inner !== hit; ) hit = inner;
      const ours = [el, ...(el.labels ?? [])].some((target) => within(hit, target));
      if (!force && !ours) {
        const what = hit?.cloneNode().outerHTML.slice(0, 120);
        return what ? `${what} is in the way` : "it is outside the window";
      }
      return [x, y, box.x, box.y];
    },
  };

  return {
    // For `recorder.js`.
    parts: { select, implicit, nameOf, clean, visible, toggles },
    find,
    async read(root, steps, options, reader, argument) {
      const el = await find(root, steps, options);
      return typeof el === "string" ? { lacks: el } : { value: await readers[reader](el, argument) };
    },
    // Without waiting.
    test(root, steps, strict, state) {
      const el = single(root, steps, strict);
      return el ? states[state](el) : state === "hidden";
    },
    count: (root, steps) => select(root, steps).length,
    all: (root, steps) => select(root, steps),
    texts: (root, steps, property) => select(root, steps).map((el) => el[property] ?? ""),
    async gone(root, steps, { strict, state, timeout }) {
      const end = performance.now() + timeout;
      for (;;) {
        const el = single(root, steps, strict);
        if (!el?.isConnected || (state === "hidden" && !visible(el))) return true;
        if (performance.now() >= end) return false;
        await wait(20);
      }
    },
    act: (el, action, argument) => actions[action](el, argument),
    async setContent(html) {
      document.open();
      document.write(html);
      document.close();
      if (document.readyState !== "complete") {
        await new Promise((resolve) => addEventListener("load", resolve, { once: true }));
      }
    },
  };
};

// Reports the web vitals (https://web.dev/articles/vitals) of each document.
const vitalsScript = () => {
  const report = globalThis.__loadr_vital;
  delete globalThis.__loadr_vital;
  if (window !== window.top || !/^http/.test(location.protocol) || !report) return;
  const send = (name, value) => report(JSON.stringify([name, value]));
  const observe = (type, handle, options) => {
    try {
      new PerformanceObserver((list) => list.getEntries().forEach(handle)).observe({
        type,
        buffered: true,
        ...options,
      });
    } catch {
      // This Chrome does not have it.
    }
  };
  const [navigation] = performance.getEntriesByType("navigation");
  if (navigation) send("ttfb", navigation.responseStart);
  observe("paint", (entry) => {
    if (entry.name !== "first-contentful-paint") return;
    send("fcp", entry.startTime);
    send("cls", worst);
  });
  observe("largest-contentful-paint", (entry) => send("lcp", entry.startTime));
  // The worst burst of shifts: at most 5 s long, with gaps below 1 s.
  let [worst, sum, first, last] = [0, 0, -Infinity, -Infinity];
  observe("layout-shift", (entry) => {
    if (entry.hadRecentInput) return;
    if (entry.startTime - last > 1000 || entry.startTime - first > 5000) {
      [sum, first] = [0, entry.startTime];
    }
    last = entry.startTime;
    sum += entry.value;
    if (sum > worst) send("cls", (worst = sum));
  });
  // The slowest interaction, leaving out one for every 50.
  const slowest = new Map();
  observe(
    "event",
    ({ interactionId: id, duration }) => {
      if (!id) return;
      slowest.set(id, Math.max(slowest.get(id) ?? 0, duration));
      const sorted = [...slowest.values()].sort((a, b) => b - a);
      send("inp", sorted[Math.floor(sorted.length / 50)]);
    },
    { durationThreshold: 16 }
  );
};
const vitalLimits = {
  ttfb: [800, 1800], fcp: [1800, 3000], lcp: [2500, 4000], inp: [200, 500], cls: [0.1, 0.25],
};

// ----- values ---------------------------------------------------------------------------
const argumentOf = (value) => {
  if (value instanceof JSHandle) return { objectId: value.objectId };
  if (value === undefined) return {};
  if (typeof value === "bigint") return { unserializableValue: `${value}n` };
  if (typeof value === "number" && (!Number.isFinite(value) || Object.is(value, -0))) {
    return { unserializableValue: Object.is(value, -0) ? "-0" : String(value) };
  }
  if (typeof value === "function") throw new TypeError("functions cannot be passed to the page");
  return { value };
};
const valueOf = ({ value, unserializableValue: text }) => {
  if (text === undefined) return value;
  return text.endsWith("n") ? BigInt(text.slice(0, -1)) : Number(text);
};
const base64 = (data) => __loadr_b64encode(typeof data === "string" ? __loadr_utf8_encode(data) : data);
const wantedText = (text, { exact = false } = {}) =>
  text instanceof RegExp
    ? { source: text.source, flags: text.flags.replace(/[gy]/g, "") }
    : { text: String(text), exact: !!exact };
const urlMatcher = (wanted) => {
  if (typeof wanted === "function") return (url) => wanted(new URL(url));
  if (wanted instanceof RegExp) return (url) => new RegExp(wanted.source, wanted.flags).test(url);
  const text = String(wanted);
  const pattern = text.replace(/\*\*\/?|\*|\{|\}|,|[.+^$()|[\]\\?]/g, (part) => {
    if (part[0] === "*") return part[1] ? ".*" : "[^/]*";
    if (part === "{") return "(?:";
    if (part === "}") return ")";
    if (part === ",") return text.includes("{") ? "|" : ",";
    return `\\${part}`;
  });
  const glob = new RegExp(`^${pattern}$`);
  return (url) => url === text || glob.test(url);
};
// Selectors are CSS, XPath or "text=...", also chained with " >> ".
const parseSelector = (selector) => {
  if (typeof selector !== "string") throw new TypeError("a selector is a string");
  return selector.split(/\s*>>\s*/).map((part) => {
    const [, engine, rest] = /^(css|xpath|text|id|nth|visible|data-testid)=(.*)$/s.exec(part) ?? [];
    if (engine === "nth") return ["nth", Number(rest)];
    if (engine === "visible") return ["visible", rest === "true"];
    if (engine === "id" || engine === "data-testid") {
      return ["attribute", { name: engine, value: { text: rest, exact: true } }];
    }
    if (engine === "text" || (!engine && /^(["']).*\1$/s.test(part))) {
      const text = rest ?? part;
      const [, source, flags] = /^\/(.*)\/([a-z]*)$/s.exec(text) ?? [];
      if (source !== undefined) return ["text", { source, flags }];
      const quoted = /^(["'])(.*)\1$/s.exec(text);
      return ["text", { text: quoted?.[2] ?? text, exact: !!quoted }];
    }
    if (engine === "xpath" || (!engine && /^\(*(\/\/|\.\.)/.test(part))) {
      const path = rest ?? part;
      // Searches below an element when chained.
      return ["xpath", path.replace(/^(\(*)\//, "$1./")];
    }
    return ["css", rest ?? part];
  });
};

// ----- keyboard and mouse ----------------------------------------------------------------
const MODIFIERS = { Alt: 1, Control: 2, Meta: 4, Shift: 8 };
const namedKeys = {
  Backspace: [8], Tab: [9], Enter: [13, "\r"], Shift: [16], Control: [17], Alt: [18], Pause: [19],
  CapsLock: [20], Escape: [27], PageUp: [33], PageDown: [34], End: [35], Home: [36],
  ArrowLeft: [37], ArrowUp: [38], ArrowRight: [39], ArrowDown: [40], Insert: [45], Delete: [46],
  Meta: [91], ContextMenu: [93],
};
for (let i = 1; i <= 12; i++) namedKeys[`F${i}`] = [111 + i];
// US layout: key, with shift, code, number.
const symbolKeys = [
  ["`", "~", "Backquote", 192], ["-", "_", "Minus", 189], ["=", "+", "Equal", 187],
  ["[", "{", "BracketLeft", 219], ["]", "}", "BracketRight", 221], ["\\", "|", "Backslash", 220],
  [";", ":", "Semicolon", 186], ["'", '"', "Quote", 222], [",", "<", "Comma", 188],
  [".", ">", "Period", 190], ["/", "?", "Slash", 191], [" ", " ", "Space", 32],
  ...[..."0123456789"].map((digit, i) => [digit, ")!@#$%^&*("[i], `Digit${digit}`, 48 + i]),
  ..."abcdefghijklmnopqrstuvwxyz"
    .split("")
    .map((letter, i) => [letter, letter.toUpperCase(), `Key${letter.toUpperCase()}`, 65 + i]),
];
// `undefined` for characters that are not on the keyboard.
const describeKey = (name, shift) => {
  const side = /^(Shift|Control|Alt|Meta)(Left|Right)$/.exec(name);
  const key = side ? side[1] : name === "\n" ? "Enter" : name;
  if (Object.hasOwn(namedKeys, key)) {
    const [number, text] = namedKeys[key];
    const code = side ? name : key in MODIFIERS ? `${key}Left` : key;
    return { key, code, number, text };
  }
  const found = symbolKeys.find(([plain, shifted, code]) => [plain, shifted, code].includes(name));
  if (!found) return undefined;
  const [plain, shifted, code, number] = found;
  const text = name === code ? (shift ? shifted : plain) : name;
  return { key: text, code, number, text };
};

// What Command and a key do on a Mac, where Chrome leaves that to the system's menus.
const macCommands = { a: "selectAll", c: "copy", v: "paste", x: "cut", z: "undo" };

class Keyboard {
  #page;
  #held = new Set();
  constructor(page) {
    this.#page = page;
  }
  get modifiers() {
    return [...this.#held].reduce((bits, key) => bits | (MODIFIERS[key] ?? 0), 0);
  }
  async #send(type, { key, code, number, text }) {
    // With Ctrl, Alt or Meta a key is a command, not text.
    const typed = type === "keyDown" && !(this.modifiers & 7) ? text : undefined;
    const command =
      type === "keyDown" && this.#page.onMac && this.modifiers === MODIFIERS.Meta
        ? macCommands[key.toLowerCase()]
        : undefined;
    await this.#page.send("Input.dispatchKeyEvent", {
      type: type === "keyDown" && !typed ? "rawKeyDown" : type,
      modifiers: this.modifiers,
      key,
      code,
      windowsVirtualKeyCode: number,
      text: typed,
      unmodifiedText: typed,
      commands: command && [command],
    });
  }
  #describe(name) {
    if (name === "ControlOrMeta") name = this.#page.onMac ? "Meta" : "Control";
    const key = describeKey(name, this.#held.has("Shift"));
    if (!key) throw new Error(`keyboard: unknown key "${name}"`);
    return key;
  }
  async down(name) {
    const key = this.#describe(name);
    this.#held.add(key.key);
    await this.#send("keyDown", key);
  }
  async up(name) {
    const key = this.#describe(name);
    this.#held.delete(key.key);
    await this.#send("keyUp", key);
  }
  // One key, or some held together: "Control+A".
  async press(keys, { delay } = {}) {
    const names = String(keys).split(/(?<=.)\+(?=.)/s);
    for (const name of names) await this.down(name);
    if (delay) await pause(delay);
    for (const name of names.reverse()) await this.up(name);
  }
  async type(text, { delay } = {}) {
    for (const character of String(text)) {
      if (describeKey(character)) await this.press(character);
      else await this.insertText(character);
      if (delay) await pause(delay);
    }
  }
  async insertText(text) {
    await this.#page.send("Input.insertText", { text: String(text) });
  }
}

class Mouse {
  #page;
  #at = { x: 0, y: 0 };
  #button = "none";
  constructor(page) {
    this.#page = page;
  }
  async #send(type, fields) {
    await this.#page.send("Input.dispatchMouseEvent", {
      type,
      ...this.#at,
      button: this.#button,
      modifiers: this.#page.keyboard.modifiers,
      ...fields,
    });
  }
  async move(x, y, { steps = 1 } = {}) {
    const from = this.#at;
    for (let i = 1; i <= steps; i++) {
      this.#at = { x: from.x + ((x - from.x) * i) / steps, y: from.y + ((y - from.y) * i) / steps };
      await this.#send("mouseMoved");
    }
  }
  async down({ button = "left", clickCount = 1 } = {}) {
    this.#button = button;
    await this.#send("mousePressed", { clickCount });
  }
  async up({ button = "left", clickCount = 1 } = {}) {
    await this.#send("mouseReleased", { button, clickCount });
    this.#button = "none";
  }
  async click(x, y, { button, clickCount = 1, delay } = {}) {
    await this.move(x, y);
    for (let count = 1; count <= clickCount; count++) {
      await this.down({ button, clickCount: count });
      if (delay) await pause(delay);
      await this.up({ button, clickCount: count });
    }
  }
  async dblclick(x, y, options) {
    await this.click(x, y, { ...options, clickCount: 2 });
  }
  async dblClick(x, y, options) {
    await this.dblclick(x, y, options);
  }
  async wheel(deltaX, deltaY) {
    await this.#send("mouseWheel", { deltaX, deltaY });
  }
}

class Touchscreen {
  #page;
  constructor(page) {
    this.#page = page;
  }
  async tap(x, y) {
    const { modifiers } = this.#page.keyboard;
    const touch = (type, touchPoints) =>
      this.#page.send("Input.dispatchTouchEvent", { type, touchPoints, modifiers });
    await touch("touchStart", [{ x, y }]);
    await touch("touchEnd", []);
  }
}

// ----- elements -----------------------------------------------------------------------------
class JSHandle {
  constructor(frame, { objectId, ...object }) {
    this.frame = frame;
    this.objectId = objectId;
    this.object = object;
  }
  async evaluate(fn, ...args) {
    return this.frame.run(fn, [this, ...args]);
  }
  async evaluateHandle(fn, ...args) {
    return this.frame.runHandle(fn, [this, ...args]);
  }
  async jsonValue() {
    if (!this.objectId) return valueOf(this.object);
    return this.evaluate((value) => value);
  }
  async getProperties() {
    const options = { objectId: this.objectId, ownProperties: true };
    const { result } = await this.frame.page().send("Runtime.getProperties", options);
    const own = result.filter((property) => property.enumerable && property.value);
    return new Map(own.map(({ name, value }) => [name, this.frame.handle(value)]));
  }
  asElement() {
    return this instanceof ElementHandle ? this : null;
  }
  async dispose() {
    if (!this.objectId) return;
    await this.frame.page().send("Runtime.releaseObject", { objectId: this.objectId });
  }
}

// Methods that locators, element handles, frames and pages share are written once,
// here, and copied below.
class Locator {
  // `source`: a Frame, or a FrameLocator that finds one. `root`: search below it.
  constructor(source, steps, { strict = true, root } = {}) {
    Object.defineProperties(this, {
      source: { value: source },
      steps: { value: steps },
      strict: { value: strict },
      root: { value: root },
    });
  }
  #deeper(...steps) {
    const { strict, root } = this;
    return new Locator(this.source, [...this.steps, ...steps], { strict, root });
  }
  #deadline(options) {
    const timeout = milliseconds(options?.timeout) ?? this.source.page().timeout;
    return Date.now() + (timeout || 86_400_000);
  }
  #failed(action, lacks) {
    const path = this.steps.map((step) => JSON.stringify(step[1])).join(" >> ") || "the element";
    return timeoutError(`${action}: timed out, ${path} is not ${lacks}`);
  }
  async #handle(action, needs, deadline) {
    const frame = await this.source.resolve(deadline);
    const { strict } = this;
    const el = await frame.call("find", deadline, (timeout) => [
      this.root, this.steps, { strict, needs, timeout },
    ]);
    if (el instanceof ElementHandle) return el;
    throw this.#failed(action, el.object.value);
  }
  async #read(action, reader, argument, options) {
    const deadline = this.#deadline(options);
    const frame = await this.source.resolve(deadline);
    const { strict } = this;
    const { lacks, value } = await frame.callValue("read", deadline, (timeout) => [
      this.root, this.steps, { strict, timeout }, reader, argument,
    ]);
    if (lacks) throw this.#failed(action, lacks);
    return value;
  }
  async #act(name, action, argument, needs, options) {
    const el = await this.#handle(name, options?.force ? [] : needs, this.#deadline(options));
    try {
      return await el.frame.callValue("act", 0, () => [el, action, argument]);
    } finally {
      quietly(el.dispose());
    }
  }
  async #point(name, options, use) {
    const deadline = this.#deadline(options);
    const needs = options?.force ? [] : ["visible", "enabled", "stable"];
    const { position, force } = options ?? {};
    for (;;) {
      const el = await this.#handle(name, needs, deadline);
      try {
        const aim = await el.frame.callValue("act", 0, () => [el, "aim", { position, force }]);
        if (typeof aim !== "string") {
          const [dx, dy] = await el.frame.offset(el, aim[2], aim[3]);
          if (!options?.trial) await use(el.frame.page(), aim[0] + dx, aim[1] + dy);
          return;
        }
        if (Date.now() >= deadline) throw timeoutError(`${name}: timed out, ${aim}`);
      } finally {
        quietly(el.dispose());
      }
      await pause(50);
    }
  }
  async #withModifiers(page, modifiers = [], use) {
    for (const key of modifiers) await page.keyboard.down(key);
    try {
      await use();
    } finally {
      for (const key of modifiers) await page.keyboard.up(key);
    }
  }

  locator(selector, options) {
    const steps = selector instanceof Locator ? selector.steps : parseSelector(selector);
    return this.#deeper(...steps).filter(options);
  }
  filter({ hasText, hasNotText, has, hasNot, visible } = {}) {
    const steps = [];
    if (hasText !== undefined) steps.push(["hasText", wantedText(hasText)]);
    if (hasNotText !== undefined) steps.push(["hasNotText", wantedText(hasNotText)]);
    if (has) steps.push(["has", has.steps]);
    if (hasNot) steps.push(["hasNot", hasNot.steps]);
    if (visible !== undefined) steps.push(["visible", !!visible]);
    return steps.length ? this.#deeper(...steps) : this;
  }
  nth(n) {
    return this.#deeper(["nth", n]);
  }
  first() {
    return this.nth(0);
  }
  last() {
    return this.nth(-1);
  }
  getByText(text, options) {
    return this.#deeper(["text", wantedText(text, options)]);
  }
  getByLabel(text, options) {
    return this.#deeper(["label", wantedText(text, options)]);
  }
  getByRole(role, { name, exact, ...options } = {}) {
    const wanted = name === undefined ? {} : { name: wantedText(name, { exact }) };
    return this.#deeper(["role", { ...options, ...wanted, role: String(role).toLowerCase() }]);
  }
  getByTestId(id) {
    return this.#byAttribute("data-testid", id, { exact: true });
  }
  getByPlaceholder(text, options) {
    return this.#byAttribute("placeholder", text, options);
  }
  getByAltText(text, options) {
    return this.#byAttribute("alt", text, options);
  }
  getByTitle(text, options) {
    return this.#byAttribute("title", text, options);
  }
  #byAttribute(name, text, options) {
    return this.#deeper(["attribute", { name, value: wantedText(text, options) }]);
  }
  frameLocator(selector) {
    return new FrameLocator(this.locator(selector));
  }
  contentFrame() {
    return new FrameLocator(this);
  }

  async count() {
    const frame = await this.source.resolve(this.#deadline());
    return frame.callValue("count", 0, () => [this.root, this.steps]);
  }
  async all() {
    return Array.from({ length: await this.count() }, (_, i) => this.nth(i));
  }
  async #texts(property) {
    const frame = await this.source.resolve(this.#deadline());
    return frame.callValue("texts", 0, () => [this.root, this.steps, property]);
  }
  async allTextContents() {
    return this.#texts("textContent");
  }
  async allInnerTexts() {
    return this.#texts("innerText");
  }
  async elementHandle(options) {
    return this.#handle("elementHandle()", [], this.#deadline(options));
  }
  async waitFor({ state = "visible", ...options } = {}) {
    const deadline = this.#deadline(options);
    if (state === "visible" || state === "attached") {
      const needs = state === "visible" ? ["visible"] : [];
      quietly((await this.#handle("waitFor()", needs, deadline)).dispose());
      return;
    }
    if (state !== "hidden" && state !== "detached") throw new Error(`waitFor(): state "${state}"`);
    const frame = await this.source.resolve(deadline);
    const { root, steps, strict } = this;
    const gone = await frame.callValue("gone", deadline, (timeout) => [
      root, steps, { strict, state, timeout },
    ]);
    if (!gone) throw this.#failed("waitFor()", state);
  }

  async evaluate(fn, argument, options) {
    const el = await this.#handle("evaluate()", [], this.#deadline(options));
    return el.frame.run(fn, [el, argument]).finally(() => quietly(el.dispose()));
  }
  async evaluateHandle(fn, argument, options) {
    const el = await this.#handle("evaluateHandle()", [], this.#deadline(options));
    return el.frame.runHandle(fn, [el, argument]).finally(() => quietly(el.dispose()));
  }

  async textContent(options) {
    return this.#read("textContent()", "textContent", undefined, options);
  }
  async innerText(options) {
    return this.#read("innerText()", "innerText", undefined, options);
  }
  async innerHTML(options) {
    return this.#read("innerHTML()", "innerHTML", undefined, options);
  }
  async inputValue(options) {
    return this.#read("inputValue()", "inputValue", undefined, options);
  }
  async getAttribute(name, options) {
    return this.#read("getAttribute()", "getAttribute", String(name), options);
  }
  async #test(state) {
    const frame = await this.source.resolve(this.#deadline());
    return frame.callValue("test", 0, () => [this.root, this.steps, this.strict, state]);
  }
  async isVisible() {
    return this.#test("visible");
  }
  async isHidden() {
    return this.#test("hidden");
  }
  // `ratio`: how much of it must be, from 0, for any part, to 1.
  async isInViewport({ ratio = 0, ...options } = {}) {
    return this.#read("isInViewport()", "inViewport", ratio, options);
  }
  async isEnabled(options) {
    return this.#read("isEnabled()", "is", "enabled", options);
  }
  async isDisabled(options) {
    return this.#read("isDisabled()", "is", "disabled", options);
  }
  async isEditable(options) {
    return this.#read("isEditable()", "is", "editable", options);
  }
  async isChecked(options) {
    return this.#read("isChecked()", "is", "checked", options);
  }
  async boundingBox(options) {
    const el = await this.#handle("boundingBox()", [], this.#deadline(options));
    try {
      const box = await el.evaluate((el) => {
        const { x, y, width, height } = el.getBoundingClientRect();
        const [part] = el.getClientRects();
        return part && { x, y, width, height, part: [part.x, part.y] };
      });
      if (!box) return null;
      const { part, ...rest } = box;
      const [dx, dy] = await el.frame.offset(el, ...part);
      return { ...rest, x: rest.x + dx, y: rest.y + dy };
    } finally {
      quietly(el.dispose());
    }
  }

  async click(options = {}) {
    const { modifiers, button, clickCount, delay } = options;
    await this.#point("click()", options, (page, x, y) =>
      this.#withModifiers(page, modifiers, () =>
        page.mouse.click(x, y, { button, clickCount, delay })
      )
    );
  }
  async dblclick(options) {
    await this.click({ ...options, clickCount: 2 });
  }
  async tap(options = {}) {
    await this.#point("tap()", options, (page, x, y) =>
      this.#withModifiers(page, options.modifiers, () => page.touchscreen.tap(x, y))
    );
  }
  async hover(options = {}) {
    await this.#point("hover()", options, (page, x, y) =>
      this.#withModifiers(page, options.modifiers, () => page.mouse.move(x, y))
    );
  }
  async setChecked(wanted, options) {
    if ((await this.isChecked(options)) === !!wanted) return;
    await this.click(options);
    if (!options?.trial && (await this.isChecked(options)) !== !!wanted) {
      throw new Error(`setChecked(): the click did not ${wanted ? "check" : "uncheck"} it`);
    }
  }
  async check(options) {
    await this.setChecked(true, options);
  }
  async uncheck(options) {
    await this.setChecked(false, options);
  }
  async fill(text, options) {
    await this.#act("fill()", "fill", String(text), ["visible", "editable"], options);
  }
  async clear(options) {
    await this.fill("", options);
  }
  async selectOption(values, options) {
    const wanted = [values ?? []].flat().map((value) =>
      typeof value === "object" ? value : String(value)
    );
    return this.#act("selectOption()", "select", wanted, ["visible", "enabled"], options);
  }
  // `{ name, mimeType, buffer }`: contents that the script has, from `open()` say.
  async setInputFiles(files, options) {
    const list = [files ?? []].flat().map((file) => {
      if (typeof file !== "object" || file.buffer === undefined) {
        throw new TypeError("setInputFiles() takes { name, mimeType, buffer }");
      }
      return { name: file.name, mimeType: file.mimeType, data: base64(file.buffer) };
    });
    await this.#act("setInputFiles()", "files", list, ["enabled"], options);
  }
  async focus(options) {
    await this.#act("focus()", "focus", undefined, [], options);
  }
  async blur(options) {
    await this.#act("blur()", "blur", undefined, [], options);
  }
  async selectText(options) {
    await this.#act("selectText()", "selectText", undefined, ["visible"], options);
  }
  async scrollIntoViewIfNeeded(options) {
    await this.#act("scrollIntoViewIfNeeded()", "scroll", undefined, ["stable"], options);
  }
  async dispatchEvent(type, init, options) {
    await this.#act("dispatchEvent()", "dispatch", { type: String(type), init }, [], options);
  }
  async press(keys, options) {
    await this.focus(options);
    await this.source.page().keyboard.press(keys, options);
  }
  async type(text, options) {
    await this.focus(options);
    await this.source.page().keyboard.type(text, options);
  }
  async pressSequentially(text, options) {
    await this.type(text, options);
  }
  async screenshot(options) {
    await this.scrollIntoViewIfNeeded(options);
    const box = await this.boundingBox(options);
    if (!box) throw new Error("screenshot(): the element is not visible");
    return this.source.page().screenshot({ ...options, clip: box, fullPage: false });
  }
}

const LOCATORS = [
  "getByText", "getByLabel", "getByRole", "getByTestId", "getByPlaceholder", "getByAltText",
  "getByTitle", "frameLocator",
];
const ON_ELEMENT = [
  "textContent", "innerText", "innerHTML", "inputValue", "getAttribute", "isVisible", "isHidden",
  "isEnabled", "isDisabled", "isEditable", "isChecked", "click", "dblclick", "tap", "hover",
  "setChecked", "check", "uncheck", "fill", "selectOption", "setInputFiles", "focus",
  "dispatchEvent", "press", "type",
];

class ElementHandle extends JSHandle {
  #as(steps = [], strict = false) {
    return new Locator(this.frame, steps, { strict, root: this });
  }
  async $(selector) {
    const locator = this.#as(parseSelector(selector));
    return (await locator.count()) ? locator.elementHandle() : null;
  }
  async $$(selector) {
    return this.frame.elements(this, parseSelector(selector));
  }
  async waitForSelector(selector, options) {
    return waitForSelector(this.#as(parseSelector(selector), options?.strict), options);
  }
  async contentFrame() {
    return this.frame.page().frameOf(this);
  }
  async ownerFrame() {
    return this.frame;
  }
  async waitForElementState(state, { timeout } = {}) {
    const end = Date.now() + (milliseconds(timeout) ?? this.frame.page().timeout);
    if (state === "hidden") return this.#as().waitFor({ state, timeout });
    const test = `is${state[0].toUpperCase()}${state.slice(1)}`;
    if (state !== "stable" && !this[test]) throw new Error(`waitForElementState(): "${state}"`);
    if (state === "stable") return this.scrollIntoViewIfNeeded({ timeout });
    while (!(await this[test]())) {
      if (Date.now() > end) throw timeoutError(`waitForElementState(): timed out, not ${state}`);
      await pause(20);
    }
  }
  static {
    const more = ["boundingBox", "selectText", "scrollIntoViewIfNeeded", "screenshot"];
    for (const name of [...ON_ELEMENT, ...more]) {
      this.prototype[name] = async function (...args) {
        return this.#as()[name](...args);
      };
    }
  }
}

class FrameLocator {
  #owner;
  constructor(owner) {
    this.#owner = owner;
  }
  page() {
    return this.#owner.source.page();
  }
  async resolve(deadline) {
    const el = await this.#owner.elementHandle({ timeout: Math.max(deadline - Date.now(), 1) });
    try {
      const frame = await this.page().frameOf(el);
      if (!frame) throw new Error("frameLocator(): the element is not an iframe");
      return frame;
    } finally {
      quietly(el.dispose());
    }
  }
  owner() {
    return this.#owner;
  }
  locator(selector, options) {
    return new Locator(this, []).locator(selector, options);
  }
  static {
    for (const name of LOCATORS) {
      this.prototype[name] = function (...args) {
        return new Locator(this, [])[name](...args);
      };
    }
  }
}

const waitForSelector = async (locator, { state = "visible", ...options } = {}) => {
  await locator.waitFor({ state, ...options });
  return state === "visible" || state === "attached" ? locator.elementHandle(options) : null;
};

// ----- frames ---------------------------------------------------------------------------------
class Frame {
  #page;
  #context;
  #library;
  constructor(page, id, parent) {
    this.#page = page;
    this.id = id;
    this.parent = parent;
    this.info = { url: "", name: "" };
    this.document = undefined;
    this.reached = new Set();
    this.detached = false;
  }
  page() {
    return this.#page;
  }
  resolve() {
    return this;
  }
  setContext(context) {
    this.#context = context;
    this.#library = undefined;
  }
  // The id of the JavaScript context of the current document.
  async #ready(deadline) {
    if (this.#context === undefined) {
      await this.#page.until(
        () => this.#context !== undefined || this.detached,
        Math.max(deadline, Date.now() + 5000),
        "the page has no document"
      );
    }
    if (this.detached) throw new Error("the frame has left the page");
    return this.#context;
  }
  async #send(declaration, args, byValue, context) {
    const { result, exceptionDetails } = await this.#page.send("Runtime.callFunctionOn", {
      functionDeclaration: declaration,
      executionContextId: context,
      arguments: args.map(argumentOf),
      returnByValue: byValue,
      awaitPromise: true,
      userGesture: true,
    });
    if (exceptionDetails) {
      const { exception, text } = exceptionDetails;
      throw new Error(exception?.description ?? String(exception?.value ?? text));
    }
    return byValue ? valueOf(result) : this.handle(result);
  }
  handle(object) {
    return object.subtype === "node" ? new ElementHandle(this, object) : new JSHandle(this, object);
  }
  // Runs a function of `pageLibrary`; until `deadline` again if the document is
  // replaced meanwhile. `args` gets the time left.
  async #call(name, deadline, args, byValue) {
    for (;;) {
      const context = await this.#ready(deadline);
      try {
        this.#library ??= this.#send(pageLibrary.toString(), [], false, context);
        const run = "async (library, name, ...args) => library[name](...args)";
        const timeout = Math.max(deadline - Date.now(), 0);
        return await this.#send(run, [await this.#library, name, ...args(timeout)], byValue, context);
      } catch (error) {
        const replaced = /context|Inspected target navigated|Could not find object/.test(error.message);
        if (this.#context === context) this.#library = undefined;
        if (!replaced || Date.now() >= deadline) throw error;
        await pause(20);
      }
    }
  }
  call(name, deadline, args) {
    return this.#call(name, deadline, args, false);
  }
  callValue(name, deadline, args) {
    return this.#call(name, deadline, args, true);
  }
  // A function of the script, or an expression.
  async #run(fn, args, byValue) {
    const context = await this.#ready(0);
    if (typeof fn === "function") return this.#send(fn.toString(), args, byValue, context);
    const code = `(...args) => { const value = (0, eval)(${JSON.stringify(String(fn))}); return typeof value === "function" ? value(...args) : value; }`;
    return this.#send(code, args, byValue, context);
  }
  run(fn, args) {
    return this.#run(fn, args, true);
  }
  runHandle(fn, args) {
    return this.#run(fn, args, false);
  }
  // From this frame's coordinates to the page's; `x` and `y` are those of `el`.
  async offset(el, x, y) {
    if (!this.parent) return [0, 0];
    const { quads } = await this.#page.send("DOM.getContentQuads", { objectId: el.objectId });
    return quads.length ? [quads[0][0] - x, quads[0][1] - y] : [0, 0];
  }
  async elements(root, steps) {
    const list = await this.call("all", 0, () => [root, steps]);
    const found = [...(await list.getProperties()).values()].filter((el) => el.asElement());
    quietly(list.dispose());
    return found;
  }

  url() {
    return this.info.url;
  }
  name() {
    return this.info.name;
  }
  parentFrame() {
    return this.parent ?? null;
  }
  childFrames() {
    return this.#page.frames().filter((frame) => frame.parent === this);
  }
  isDetached() {
    return this.detached;
  }
  async frameElement() {
    if (!this.parent) throw new Error("frameElement(): the main frame is not in an element");
    for (const el of await this.parent.elements(undefined, parseSelector("iframe, frame"))) {
      if ((await this.#page.frameOf(el)) === this) return el;
      quietly(el.dispose());
    }
    throw new Error("frameElement(): the frame has left the page");
  }
  async evaluate(fn, ...args) {
    return this.run(fn, args);
  }
  async evaluateHandle(fn, ...args) {
    return this.runHandle(fn, args);
  }
  async title() {
    return this.run(() => document.title, []);
  }
  async content() {
    return this.run(() => {
      const type = document.doctype ? new XMLSerializer().serializeToString(document.doctype) : "";
      return type + document.documentElement.outerHTML;
    }, []);
  }
  async setContent(html, options) {
    const deadline = this.#page.deadline(options, true);
    // The new document may take the context along.
    await this.callValue("setContent", 0, () => [String(html)]).catch(() => {});
    await this.#page.until(() => this.reached.has("load"), deadline, "setContent()");
  }
  locator(selector, options) {
    return new Locator(this, []).locator(selector, options);
  }
  async $(selector) {
    return (await this.elements(undefined, [...parseSelector(selector), ["nth", 0]]))[0] ?? null;
  }
  async $$(selector) {
    return this.elements(undefined, parseSelector(selector));
  }
  async waitForSelector(selector, options) {
    const strict = !!options?.strict;
    return waitForSelector(new Locator(this, parseSelector(selector), { strict }), options);
  }
  async waitForFunction(fn, { timeout, polling } = {}, ...args) {
    const deadline = this.#page.deadline({ timeout });
    for (;;) {
      const result = await this.runHandle(fn, args).catch((error) => {
        if (!/context|navigated/.test(error.message)) throw error;
      });
      if (result && (result.objectId || valueOf(result.object))) return result;
      if (Date.now() >= deadline) throw timeoutError("waitForFunction(): timed out");
      await pause(typeof polling === "number" ? polling : 50);
    }
  }
  async waitForTimeout(ms) {
    await pause(ms);
  }

  #arrived(waitUntil = "load") {
    const names = { load: "load", domcontentloaded: "DOMContentLoaded", networkidle: "networkIdle" };
    if (waitUntil === "commit") return true;
    if (!names[waitUntil]) throw new Error(`waitUntil: unknown state "${waitUntil}"`);
    return this.reached.has(names[waitUntil]);
  }
  async waitForLoadState(state = "load", options) {
    const deadline = this.#page.deadline(options, true);
    await this.#page.until(() => this.#arrived(state), deadline, `waitForLoadState("${state}")`);
  }
  async goto(url, { waitUntil, referer, ...options } = {}) {
    const deadline = this.#page.deadline(options, true);
    const target = this.#page.absolute(url);
    const what = `goto(${publicPart(target)})`;
    this.#page.context().opens(target);
    const { loaderId, errorText } = await this.#page.within(
      this.#page.send("Page.navigate", { url: target, referrer: referer, frameId: this.id }),
      deadline,
      what
    );
    if (errorText) throw new Error(`${what}: ${errorText}`);
    // Else it only moved within the document.
    if (!loaderId) return null;
    const there = () => this.document === loaderId && this.#arrived(waitUntil);
    await this.#page.until(there, deadline, what);
    return this.#page.documentResponse(loaderId);
  }
  // Resolves after the next navigation of this frame.
  async waitForNavigation({ waitUntil, url, ...options } = {}) {
    const deadline = this.#page.deadline(options, true);
    const matches = url === undefined ? () => true : urlMatcher(url);
    const before = this.document;
    const moves = this.moves;
    await this.#page.until(
      () =>
        (this.document !== before || this.moves !== moves) &&
        matches(this.url()) &&
        this.#arrived(waitUntil),
      deadline,
      "waitForNavigation()"
    );
    return this.document === before ? null : this.#page.documentResponse(this.document);
  }
  async waitForURL(url, { waitUntil, ...options } = {}) {
    const deadline = this.#page.deadline(options, true);
    const matches = urlMatcher(url instanceof RegExp || typeof url === "function" ? url : this.#page.absolute(url));
    await this.#page.until(
      () => matches(this.url()) && this.#arrived(waitUntil),
      deadline,
      `waitForURL(${typeof url === "string" ? publicPart(url) : url})`
    );
  }
  static {
    for (const name of LOCATORS) {
      this.prototype[name] = function (...args) {
        return new Locator(this, [])[name](...args);
      };
    }
    for (const name of ON_ELEMENT) {
      this.prototype[name] = async function (selector, ...args) {
        const strict = !!args.at(-1)?.strict;
        return new Locator(this, parseSelector(selector), { strict })[name](...args);
      };
    }
  }
}
const ON_FRAME = [
  ...LOCATORS, ...ON_ELEMENT, "url", "evaluate", "evaluateHandle", "title", "content",
  "setContent", "locator", "$", "$$", "waitForSelector", "waitForFunction", "waitForTimeout",
  "waitForLoadState", "goto", "waitForNavigation", "waitForURL",
];

// ----- network ----------------------------------------------------------------------------------
const lowerCase = (headers) =>
  Object.fromEntries(Object.entries(headers ?? {}).map(([name, value]) => [name.toLowerCase(), value]));
// Chrome puts the values of headers with the same name on lines of their own.
const headerList = (headers) =>
  Object.entries(headers).flatMap(([name, values]) =>
    values.split("\n").map((value) => ({ name, value }))
  );
const headerBytes = (firstLine, headers) =>
  headerList(headers).reduce(
    (sum, { name, value }) => sum + name.length + value.length + 4,
    firstLine.length + 4
  );

// Chrome says in events of their own what really went over the network. `wire` has those
// of a request and of its redirects, and `hop` is the place in them.
class Request {
  constructor(page, event, wire, hop) {
    Object.defineProperties(this, {
      page: { value: page },
      event: { value: event },
      wire: { value: wire },
      hop: { value: hop },
    });
    this.done = false;
    this.failed = null;
    this.answer = null;
    // Times and bytes as of the end.
    this.ended = undefined;
    this.received = 0;
  }
  // The headers that Chrome sent, once it did.
  async sent() {
    const { wire, hop, page } = this;
    const there = () => wire.sent[hop] || this.answer?.plain || this.done;
    if (wire) await page.until(there, page.deadline(), "headers");
    return wire?.sent[hop] ?? this.event.request.headers;
  }
  url() {
    return this.event.request.url;
  }
  method() {
    return this.event.request.method;
  }
  headers() {
    return lowerCase(this.event.request.headers);
  }
  async allHeaders() {
    return lowerCase(await this.sent());
  }
  async headersArray() {
    return headerList(await this.sent());
  }
  async headerValue(name) {
    return (await this.allHeaders())[String(name).toLowerCase()] ?? null;
  }
  postData() {
    const body = this.postDataBuffer();
    return body && new TextDecoder().decode(body);
  }
  postDataBuffer() {
    const { postData, postDataEntries } = this.event.request;
    if (postData === undefined) return null;
    if (!postDataEntries?.every(({ bytes }) => bytes)) return __loadr_utf8_encode(postData).slice().buffer;
    const parts = postDataEntries.map(({ bytes }) => new Uint8Array(__loadr_b64decode(bytes, "std", true)));
    const body = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0));
    let at = 0;
    for (const part of parts) {
      body.set(part, at);
      at += part.length;
    }
    return body.buffer;
  }
  async size() {
    const { pathname, search } = new URL(this.url());
    const headers = headerBytes(`${this.method()} ${pathname}${search} HTTP/1.1`, await this.sent());
    return { headers, body: this.postDataBuffer()?.byteLength ?? 0 };
  }
  // In ms since `startTime`, as in the Resource Timing standard; -1: did not happen.
  timing() {
    const { wallTime, timestamp } = this.event;
    const timing = this.answer?.timing;
    const start = timing?.requestTime ?? timestamp;
    const at = (name) => timing?.[name] ?? -1;
    return {
      startTime: (wallTime + start - timestamp) * 1000,
      domainLookupStart: at("dnsStart"),
      domainLookupEnd: at("dnsEnd"),
      connectStart: at("connectStart"),
      secureConnectionStart: at("sslStart"),
      connectEnd: at("connectEnd"),
      requestStart: at("sendStart"),
      responseStart: timing?.receiveHeadersStart ?? at("receiveHeadersEnd"),
      responseEnd: this.ended === undefined ? -1 : (this.ended - start) * 1000,
    };
  }
  resourceType() {
    return (this.event.type ?? "other").toLowerCase();
  }
  isNavigationRequest() {
    return this.event.requestId === this.event.loaderId && this.event.type === "Document";
  }
  frame() {
    return this.page.frameById(this.event.frameId) ?? null;
  }
  failure() {
    return this.failed === null ? null : { errorText: this.failed };
  }
  async response() {
    await this.page.until(() => this.answer || this.done, this.page.deadline(), "response()");
    return this.answer;
  }
}

class Response {
  #request;
  #data;
  constructor(request, data, onWire) {
    this.#request = request;
    this.#data = data;
    // There is nothing more to know about its headers.
    Object.defineProperty(this, "plain", { value: !onWire });
    Object.defineProperty(this, "timing", { value: data.timing });
  }
  // The headers that Chrome received.
  async #received() {
    const { wire, hop, page } = this.#request;
    // It comes at about the same time, but might not if the page is on its way out.
    const soon = Date.now() + 1000;
    if (wire && !this.plain) await page.until(() => wire.received[hop], soon, "").catch(() => {});
    return wire?.received[hop] ?? this.#data.headers;
  }
  url() {
    return this.#data.url;
  }
  status() {
    return this.#data.status;
  }
  statusText() {
    return this.#data.statusText;
  }
  ok() {
    return this.status() === 0 || (this.status() >= 200 && this.status() < 300);
  }
  headers() {
    return lowerCase(this.#data.headers);
  }
  async allHeaders() {
    return lowerCase(await this.#received());
  }
  async headersArray() {
    return headerList(await this.#received());
  }
  async headerValue(name) {
    return (await this.allHeaders())[String(name).toLowerCase()] ?? null;
  }
  async headerValues(name) {
    return (await this.headerValue(name))?.split("\n") ?? [];
  }
  // What went over the network, so the body as it was compressed.
  async size() {
    await this.#request.page.until(() => this.#request.done, this.#request.page.deadline(), "size()");
    const headers = headerBytes(`HTTP/1.1 ${this.status()} ${this.statusText()}`, await this.#received());
    return { headers, body: Math.max(this.#request.received - headers, 0) };
  }
  request() {
    return this.#request;
  }
  frame() {
    return this.#request.frame();
  }
  async serverAddr() {
    const { remoteIPAddress: ipAddress, remotePort: port } = this.#data;
    return ipAddress ? { ipAddress, port } : null;
  }
  async securityDetails() {
    return this.#data.securityDetails ?? null;
  }
  async #body() {
    const { page, event } = this.#request;
    await page.until(() => this.#request.done, page.deadline(), "body()");
    return page.send("Network.getResponseBody", { requestId: event.requestId });
  }
  async body() {
    const { body, base64Encoded } = await this.#body();
    const bytes = base64Encoded ? __loadr_b64decode(body, "std", true) : __loadr_utf8_encode(body);
    return bytes.buffer ?? bytes;
  }
  async text() {
    const { body, base64Encoded } = await this.#body();
    return base64Encoded ? __loadr_b64decode(body) : body;
  }
  async json() {
    return JSON.parse(await this.text());
  }
}

class Route {
  #page;
  #event;
  #request;
  constructor(page, event, request) {
    this.#page = page;
    this.#event = event;
    this.#request = request;
    this.handled = false;
  }
  request() {
    return this.#request;
  }
  async #answer(method, params) {
    if (this.handled) throw new Error("the route is already handled");
    this.handled = true;
    await this.#page.send(method, { requestId: this.#event.requestId, ...params });
  }
  async abort(reason = "failed") {
    const errorReason = String(reason).replace(/^./, (c) => c.toUpperCase());
    const known = {
      Accessdenied: "AccessDenied", Addressunreachable: "AddressUnreachable",
      Blockedbyclient: "BlockedByClient", Blockedbyresponse: "BlockedByResponse",
      Connectionaborted: "ConnectionAborted", Connectionclosed: "ConnectionClosed",
      Connectionfailed: "ConnectionFailed", Connectionrefused: "ConnectionRefused",
      Connectionreset: "ConnectionReset", Internetdisconnected: "InternetDisconnected",
      Namenotresolved: "NameNotResolved", Timedout: "TimedOut",
    };
    await this.#answer("Fetch.failRequest", { errorReason: known[errorReason] ?? errorReason });
  }
  async continue({ url, method, headers, postData } = {}) {
    await this.#answer("Fetch.continueRequest", {
      url,
      method,
      headers: headers && Object.entries(headers).map(([name, value]) => ({ name, value: String(value) })),
      postData: postData === undefined ? undefined : base64(postData),
    });
  }
  async fulfill({ status = 200, headers = {}, contentType, body = "" } = {}) {
    const all = contentType ? { ...headers, "content-type": contentType } : headers;
    await this.#answer("Fetch.fulfillRequest", {
      responseCode: status,
      responseHeaders: Object.entries(all).map(([name, value]) => ({ name, value: String(value) })),
      body: base64(body),
    });
  }
}

// ----- pages --------------------------------------------------------------------------------------
class Page {
  #chrome;
  #context;
  #target;
  #session;
  #frames = new Map();
  #main;
  #contexts = new Map();
  #requests = new Map();
  #documents = new Map();
  #waiters = new Set();
  #listeners = new Map();
  #routes = [];
  #vitals;
  #viewport;
  #closed = false;
  #timeouts = {};
  #headers;

  constructor(chrome, context, target, opener) {
    this.#chrome = chrome;
    this.#context = context;
    this.#target = target;
    this.opener = async () => opener ?? null;
    this.keyboard = new Keyboard(this);
    this.mouse = new Mouse(this);
    this.touchscreen = new Touchscreen(this);
  }
  static async attach(chrome, context, targetId, opener) {
    const page = new Page(chrome, context, targetId, opener);
    await page.#attach();
    return page;
  }
  async #attach() {
    const { sessionId } = await this.#chrome.send("Target.attachToTarget", {
      targetId: this.#target,
      flatten: true,
    });
    this.#session = sessionId;
    this.#chrome.listen(sessionId, (method, params) => this.#event(method, params));
    const { options, scripts } = this.#context;
    const { viewport = { width: 1280, height: 720 }, screen } = options;
    const setup = [
      this.send("Page.enable"),
      this.send("Page.getFrameTree").then(({ frameTree }) => this.#tree(frameTree)),
      this.send("Page.setLifecycleEventsEnabled", { enabled: true }),
      this.send("Network.enable", { maxPostDataSize: 65536 }),
      this.send("Target.setAutoAttach", {
        autoAttach: true,
        waitForDebuggerOnStart: false,
        flatten: true,
        filter: [{ type: "worker" }],
      }),
      this.send("Runtime.addBinding", { name: "__loadr_vital" }),
      this.addInitScript(vitalsScript),
      ...scripts.map((source) => this.#onDocument(source)),
      this.send("Runtime.enable"),
      this.send("Emulation.setFocusEmulationEnabled", { enabled: true }),
    ];
    const on = (condition, method, params) => condition && setup.push(this.send(method, params));
    if (viewport) {
      this.#viewport = { width: viewport.width, height: viewport.height };
      setup.push(
        this.send("Emulation.setDeviceMetricsOverride", {
          ...this.#viewport,
          deviceScaleFactor: options.deviceScaleFactor ?? 1,
          mobile: !!options.isMobile,
          screenWidth: screen?.width,
          screenHeight: screen?.height,
        })
      );
    }
    const { userAgent, locale, timezoneId, colorScheme, reducedMotion, bypassCSP } = options;
    on(userAgent || locale, "Emulation.setUserAgentOverride", {
      userAgent: userAgent ?? this.#chrome.userAgent,
      acceptLanguage: locale,
    });
    // Pages that share a process share these: Chrome refuses to set them twice.
    const shared = (method, params) =>
      setup.push(
        this.send(method, params).catch((error) => {
          if (!/already in effect/.test(error.message)) throw error;
        })
      );
    if (locale) shared("Emulation.setLocaleOverride", { locale });
    if (timezoneId) shared("Emulation.setTimezoneOverride", { timezoneId });
    on(options.hasTouch, "Emulation.setTouchEmulationEnabled", { enabled: true });
    on(options.javaScriptEnabled === false, "Emulation.setScriptExecutionDisabled", { value: true });
    on(options.ignoreHTTPSErrors, "Security.setIgnoreCertificateErrors", { ignore: true });
    on(bypassCSP, "Page.setBypassCSP", { enabled: true });
    if (colorScheme || reducedMotion) setup.push(this.emulateMedia({ colorScheme, reducedMotion }));
    if (options.extraHTTPHeaders) setup.push(this.setExtraHTTPHeaders(options.extraHTTPHeaders));
    setup.push(this.applyContext());
    setup.push(this.#intercept());
    await Promise.all(setup);
  }
  // Settings of the context that can change while the page is open.
  async applyContext() {
    const { geolocation, offline } = this.#context.options;
    if (geolocation) {
      await this.send("Emulation.setGeolocationOverride", { accuracy: 0, ...geolocation });
    }
    if (offline !== undefined) await this.throttleNetwork(this.#network);
  }

  // ----- plumbing -----
  send(method, params) {
    if (this.#closed) return Promise.reject(new Error("the page is closed"));
    return this.#chrome.send(method, params, this.#session);
  }
  get onMac() {
    return /Macintosh/.test(this.#chrome.userAgent);
  }
  get timeout() {
    return this.deadline() - Date.now();
  }
  deadline(options, navigation) {
    const own = this.#timeouts;
    const shared = this.#context.timeouts;
    const timeout =
      milliseconds(options?.timeout) ??
      (navigation ? own.navigation ?? shared.navigation : undefined) ??
      own.any ?? shared.any ?? TIMEOUT;
    return Date.now() + (timeout || 86_400_000);
  }
  // Wait for something that an event from Chrome brings about.
  async until(done, deadline, what) {
    if (done()) return;
    await new Promise((resolve, reject) => {
      const waiter = { check: () => done() && finish(resolve), fail: (error) => finish(reject, error) };
      const finish = (settle, value) => {
        clearTimeout(timer);
        this.#waiters.delete(waiter);
        settle(value);
      };
      const timer = setTimeout(
        () => waiter.fail(timeoutError(`${what}: timed out`)),
        Math.max(deadline - Date.now(), 0)
      );
      this.#waiters.add(waiter);
    });
  }
  async within(promise, deadline, what) {
    let outcome;
    promise.then(
      (value) => (outcome = { value }),
      (error) => (outcome = { error })
    ).then(() => this.#wake());
    await this.until(() => outcome, deadline, what);
    if (outcome.error) throw outcome.error;
    return outcome.value;
  }
  #wake() {
    for (const waiter of [...this.#waiters]) {
      try {
        waiter.check();
      } catch (error) {
        waiter.fail(error);
      }
    }
  }
  absolute(url) {
    const { baseURL } = this.#context.options;
    return baseURL ? new URL(String(url), baseURL).href : String(url);
  }

  // ----- events from Chrome -----
  #event(method, params) {
    this.#handlers[method]?.(params);
    this.#wake();
  }
  #handlers = {
    __proto__: null,
    "Page.frameAttached": ({ frameId, parentFrameId }) => this.#frame(frameId, parentFrameId),
    "Page.frameNavigated": ({ frame }) => this.#navigated(frame),
    "Page.navigatedWithinDocument": ({ frameId, url }) => {
      const frame = this.#frame(frameId);
      frame.info = { ...frame.info, url };
      frame.moves = (frame.moves ?? 0) + 1;
      this.#emit("framenavigated", frame);
    },
    "Page.frameDetached": ({ frameId, reason }) => {
      if (reason === "swap") return;
      const frame = this.#frames.get(frameId);
      if (!frame) return;
      frame.detached = true;
      this.#frames.delete(frameId);
      this.#emit("framedetached", frame);
    },
    "Page.lifecycleEvent": ({ frameId, loaderId, name }) => {
      const frame = this.#frame(frameId);
      if (name === "init" || frame.document !== loaderId) {
        frame.document = loaderId;
        frame.reached = new Set();
      }
      frame.reached.add(name);
      if (frame === this.#main && name === "DOMContentLoaded") this.#emit("domcontentloaded", this);
      if (frame === this.#main && name === "load") this.#emit("load", this);
    },
    "Page.javascriptDialogOpening": ({ type, message, defaultPrompt }) => {
      const answer = (accept, promptText) =>
        this.send("Page.handleJavaScriptDialog", { accept, promptText });
      if (!this.#listeners.get("dialog")?.size) return quietly(answer(false));
      this.#emit("dialog", {
        type: () => type,
        message: () => message,
        defaultValue: () => defaultPrompt ?? "",
        page: () => this,
        accept: async (text) => void (await answer(true, text)),
        dismiss: async () => void (await answer(false)),
      });
    },
    "Runtime.executionContextCreated": ({ context: { id, auxData } }) => {
      if (!auxData?.frameId) return;
      const frame = this.#frame(auxData.frameId);
      this.#contexts.set(id, frame);
      if (!auxData.isDefault) return;
      frame.setContext(id);
      frame.contextId = id;
    },
    "Runtime.executionContextDestroyed": ({ executionContextId: id }) => {
      const frame = this.#contexts.get(id);
      this.#contexts.delete(id);
      if (frame?.contextId === id) frame.setContext(undefined);
    },
    "Runtime.executionContextsCleared": () => {
      for (const frame of this.#contexts.values()) frame.setContext(undefined);
      this.#contexts.clear();
    },
    "Runtime.bindingCalled": ({ name, payload, executionContextId }) => {
      if (name === "__loadr_step") {
        this.#emit("step", { payload, frame: this.#contexts.get(executionContextId) ?? this.#main });
      }
      if (name !== "__loadr_vital" || !this.#vitals) return;
      // Any script of the page could have called it.
      const [vital, value] = parseJson(payload) ?? [];
      if (Object.hasOwn(vitalLimits, vital) && value >= 0) this.#vitals.values[vital] = value;
    },
    "Runtime.consoleAPICalled": ({ type, args, executionContextId, stackTrace }) => {
      if (!this.#listeners.get("console")?.size) return;
      const frame = this.#contexts.get(executionContextId) ?? this.#main;
      const text = args.map((arg) => arg.description ?? String(valueOf(arg))).join(" ");
      const [at] = stackTrace?.callFrames ?? [];
      this.#emit("console", {
        type: () => type,
        text: () => text,
        args: () => args.map((arg) => frame.handle(arg)),
        location: () => ({ url: at?.url, lineNumber: at?.lineNumber, columnNumber: at?.columnNumber }),
        page: () => this,
      });
    },
    "Runtime.exceptionThrown": ({ exceptionDetails: { exception, text } }) =>
      this.#emit("pageerror", new Error(exception?.description ?? text)),
    "Target.attachedToTarget": ({ targetInfo: { targetId, type, url } }) => {
      if (type === "worker") this.#workers.set(targetId, { url: () => url });
    },
    "Target.detachedFromTarget": ({ targetId }) => void this.#workers.delete(targetId),
    "Network.requestWillBeSentExtraInfo": ({ requestId, headers }) =>
      void this.#onWire(requestId).sent.push(headers),
    "Network.responseReceivedExtraInfo": ({ requestId, headers }) =>
      void this.#onWire(requestId).received.push(headers),
    "Network.requestWillBeSent": (event) => {
      const previous = this.#requests.get(event.requestId);
      if (previous && event.redirectResponse) {
        previous.answer = new Response(previous, event.redirectResponse, event.redirectHasExtraInfo);
        this.#emit("response", previous.answer);
        this.#finished(previous, event.timestamp, event.redirectResponse.encodedDataLength);
      }
      const request = new Request(this, event, this.#onWire(event.requestId), (previous?.hop ?? -1) + 1);
      this.#requests.set(event.requestId, request);
      if (request.isNavigationRequest()) this.#documents.set(event.loaderId, request);
      this.#emit("request", request);
    },
    "Network.responseReceived": ({ requestId, response, hasExtraInfo }) => {
      const request = this.#requests.get(requestId);
      if (!request) return;
      request.answer = new Response(request, response, hasExtraInfo);
      this.#emit("response", request.answer);
    },
    "Network.loadingFinished": ({ requestId, timestamp, encodedDataLength }) => {
      const request = this.#requests.get(requestId);
      if (request) this.#finished(request, timestamp, encodedDataLength);
    },
    "Network.loadingFailed": ({ requestId, timestamp, errorText, canceled }) => {
      const request = this.#requests.get(requestId);
      if (!request) return;
      request.failed = errorText;
      this.#finished(request, timestamp, 0, !canceled);
    },
    "Fetch.requestPaused": (event) => this.#paused(event),
    "Fetch.authRequired": ({ requestId, request, authChallenge }) => {
      const { httpCredentials, proxy } = this.#context.options;
      const byProxy = authChallenge.source === "Proxy";
      const { username, password = "", origin } = (byProxy ? proxy : httpCredentials) ?? {};
      const asked = this.#asked.has(requestId);
      this.#asked.add(requestId);
      // Without an `origin`, the login is for the sites that the script opens, not for
      // others that these use or lead to.
      const wanted = origin
        ? origin === authChallenge.origin
        : this.#context.opened.has(new URL(request.url).origin);
      const authChallengeResponse = username !== undefined && !asked && (byProxy || wanted)
        ? { response: "ProvideCredentials", username, password }
        : { response: "CancelAuth" };
      quietly(this.send("Fetch.continueWithAuth", { requestId, authChallengeResponse }));
    },
    "Inspector.targetCrashed": () => {
      this.#emit("crash", this);
      this.#ended("the page has crashed");
    },
  };
  #asked = new Set();
  #workers = new Map();
  #wires = new Map();
  #onWire(requestId) {
    if (!this.#wires.has(requestId)) this.#wires.set(requestId, { sent: [], received: [] });
    return this.#wires.get(requestId);
  }
  ended(reason = "the page is closed") {
    this.#ended(reason);
  }
  #ended(reason) {
    if (this.#closed) return;
    this.#closed = true;
    this.#chrome.forget(this.#session, reason);
    for (const waiter of [...this.#waiters]) waiter.fail(new Error(reason));
    this.#context.gone(this);
    this.#emit("close", this);
  }
  #tree({ frame, childFrames }) {
    this.#navigated(frame);
    for (const child of childFrames ?? []) this.#tree(child);
  }
  #frame(id, parentId) {
    let frame = this.#frames.get(id);
    if (!frame) {
      frame = new Frame(this, id, this.#frames.get(parentId));
      this.#frames.set(id, frame);
      this.#main ??= frame;
      if (frame.parent) this.#emit("frameattached", frame);
    }
    return frame;
  }
  #navigated({ id, parentId, loaderId, url, urlFragment = "", name = "" }) {
    const frame = this.#frame(id, parentId);
    frame.info = { url: url + urlFragment, name };
    if (frame.document !== loaderId) {
      frame.document = loaderId;
      frame.reached = new Set();
    }
    if (frame === this.#main && this.#vitals?.document !== loaderId) {
      this.#reportVitals();
      this.#vitals = { document: loaderId, url, values: {} };
      // Of the pages before.
      for (const [key, request] of this.#requests) if (request.done) this.#requests.delete(key);
      for (const key of this.#wires.keys()) if (!this.#requests.has(key)) this.#wires.delete(key);
      // Not the next one, which may already be on its way while this is an error page.
      for (const key of this.#documents.has(loaderId) ? this.#documents.keys() : []) {
        if (key === loaderId) break;
        this.#documents.delete(key);
      }
    }
    this.#emit("framenavigated", frame);
  }
  frameById(id) {
    return this.#frames.get(id);
  }
  async frameOf(el) {
    const { node } = await this.send("DOM.describeNode", { objectId: el.objectId });
    return this.#frames.get(node.frameId) ?? null;
  }
  documentResponse(loaderId) {
    return this.#documents.get(loaderId)?.answer ?? null;
  }

  // ----- metrics -----
  // Addresses without their query, or what a "metric" listener makes of them.
  #name(url, method) {
    let name = publicPart(url);
    const tag = ({ name: other, matches }) => {
      const hit = matches.some(
        (match) => urlMatcher(match.url)(url) && (!match.method || match.method === method)
      );
      if (hit) name = String(other);
    };
    this.#emit("metric", { tag });
    return name;
  }
  #reportVitals() {
    if (!this.#vitals) return;
    const { url, values } = this.#vitals;
    this.#vitals = undefined;
    for (const [vital, value] of Object.entries(values)) {
      const [good, poor] = vitalLimits[vital];
      const rating = value <= good ? "good" : value <= poor ? "needs-improvement" : "poor";
      __loadr_metric_add(`browser_web_vital_${vital}`, "trend", value, { name: this.#name(url), rating });
    }
  }
  #finished(request, timestamp, received, broken = false) {
    request.done = true;
    request.ended = timestamp;
    request.received = received;
    const url = request.url();
    if (/^http/.test(url)) {
      const status = request.answer?.status() ?? 0;
      const method = request.method();
      const type = request.resourceType();
      const tags = { name: this.#name(url, method), method, status: String(status), type };
      const { headers, postData = "" } = request.event.request;
      const sent = Object.entries(headers).reduce((sum, [k, v]) => sum + k.length + v.length + 4, 0);
      const add = (name, kind, value) => __loadr_metric_add(`browser_${name}`, kind, value, tags);
      if (!request.failed) {
        add("http_req_duration", "trend", (timestamp - request.event.timestamp) * 1000);
      }
      add("http_req_failed", "rate", Number(broken || status >= 400));
      add("data_sent", "counter", method.length + url.length + 12 + sent + postData.length);
      add("data_received", "counter", received);
    }
    this.#emit(request.failed === null ? "requestfinished" : "requestfailed", request);
  }

  // ----- interception -----
  #intercepts = false;
  async #intercept() {
    const { httpCredentials, proxy } = this.#context.options;
    const routes = [...this.#routes, ...this.#context.routes];
    const logins = !!httpCredentials || proxy?.username !== undefined;
    const wanted = !!routes.length || logins;
    if (!wanted && !this.#intercepts) return;
    this.#intercepts = wanted;
    if (!wanted) return this.send("Fetch.disable");
    await this.send("Fetch.enable", {
      patterns: [{ urlPattern: "*" }],
      handleAuthRequests: logins,
    });
  }
  #paused(event) {
    const { request, networkId, frameId, resourceType } = event;
    const known = this.#requests.get(networkId);
    const about = known ?? new Request(this, { request, frameId, type: resourceType });
    const route = new Route(this, event, about);
    const found = [...this.#routes, ...this.#context.routes].find(({ matches }) => matches(request.url));
    if (!found) return quietly(route.continue());
    const failed = (error) => {
      if (this.isClosed()) return;
      __loadr_log("error", `route(): ${error?.message ?? error}`);
      if (!route.handled) quietly(route.abort());
    };
    try {
      Promise.resolve(found.handler(route, about)).catch(failed);
    } catch (error) {
      failed(error);
    }
  }
  async route(url, handler) {
    this.#routes.unshift({ url, handler, matches: urlMatcher(url) });
    await this.#intercept();
  }
  async unroute(url, handler) {
    const drop = (route) => route.url === url && (!handler || route.handler === handler);
    this.#routes = this.#routes.filter((route) => !drop(route));
    await this.#intercept();
  }
  async unrouteAll() {
    this.#routes = [];
    await this.#intercept();
  }
  async updateRoutes() {
    await this.#intercept();
  }

  // ----- listeners -----
  #emit(name, value) {
    for (const listener of [...(this.#listeners.get(name) ?? [])]) listener(value);
  }
  emit(name, value) {
    this.#emit(name, value);
    this.#wake();
  }
  on(name, listener) {
    if (!this.#listeners.has(name)) this.#listeners.set(name, new Set());
    this.#listeners.get(name).add(listener);
    return this;
  }
  off(name, listener) {
    this.#listeners.get(name)?.delete(listener);
    return this;
  }
  once(name, listener) {
    const once = (value) => {
      this.off(name, once);
      listener(value);
    };
    return this.on(name, once);
  }
  async waitForEvent(name, options) {
    const { predicate = () => true, ...rest } =
      typeof options === "function" ? { predicate: options } : options ?? {};
    let found;
    const listener = (value) => {
      if (!found && predicate(value)) found = { value };
    };
    this.on(name, listener);
    try {
      await this.until(() => found, this.deadline(rest), `waitForEvent("${name}")`);
      return found.value;
    } finally {
      this.off(name, listener);
    }
  }
  #waitForTraffic(name, wanted, options) {
    const matches = typeof wanted === "function" ? undefined : urlMatcher(wanted);
    const predicate = matches ? (item) => matches(item.url()) : wanted;
    return this.waitForEvent(name, { ...options, predicate });
  }
  async waitForRequest(wanted, options) {
    return this.#waitForTraffic("request", wanted, options);
  }
  async waitForResponse(wanted, options) {
    return this.#waitForTraffic("response", wanted, options);
  }

  // ----- what scripts use -----
  context() {
    return this.#context;
  }
  mainFrame() {
    return this.#main;
  }
  frames() {
    return [...this.#frames.values()];
  }
  frame(wanted) {
    const { name, url } = typeof wanted === "string" ? { name: wanted } : wanted;
    const matches = url === undefined ? undefined : urlMatcher(url);
    return this.frames().find((frame) => (matches ? matches(frame.url()) : frame.name() === name)) ?? null;
  }
  isClosed() {
    return this.#closed;
  }
  workers() {
    return [...this.#workers.values()];
  }
  setDefaultTimeout(timeout) {
    this.#timeouts.any = timeout;
  }
  setDefaultNavigationTimeout(timeout) {
    this.#timeouts.navigation = timeout;
  }
  // The web vitals of the last document are final, and recorded, only now.
  async close() {
    if (this.#closed) return;
    // Lets the last observations of the page arrive.
    const last = this.#main.run(() => new Promise((done) => setTimeout(done)), []);
    await this.within(last, Date.now() + 1000, "close()").catch(() => {});
    this.#reportVitals();
    if (this.#closed) return;
    await this.#chrome.send("Target.closeTarget", { targetId: this.#target }).catch(() => {});
    this.ended();
  }
  async bringToFront() {
    await this.send("Page.bringToFront");
  }
  async #reloaded(start, { waitUntil, ...options } = {}) {
    const moved = this.#main.waitForNavigation({ waitUntil, ...options });
    // Reported by `moved` below.
    quietly(moved);
    await start();
    return moved;
  }
  async reload(options) {
    return this.#reloaded(() => this.send("Page.reload"), options);
  }
  async #history(step, options) {
    const { currentIndex, entries } = await this.send("Page.getNavigationHistory");
    const entry = entries[currentIndex + step];
    if (!entry) return null;
    const go = () => this.send("Page.navigateToHistoryEntry", { entryId: entry.id });
    return this.#reloaded(go, options);
  }
  async goBack(options) {
    return this.#history(-1, options);
  }
  async goForward(options) {
    return this.#history(1, options);
  }
  async #onDocument(source) {
    await this.send("Page.addScriptToEvaluateOnNewDocument", { source });
  }
  async addInitScript(script, argument) {
    await this.#onDocument(initScript(script, argument));
  }
  async setExtraHTTPHeaders(headers) {
    this.#headers = headers;
    const text = Object.entries(headers).map(([name, value]) => [name, String(value)]);
    await this.send("Network.setExtraHTTPHeaders", { headers: Object.fromEntries(text) });
  }
  viewportSize() {
    return this.#viewport ?? null;
  }
  async setViewportSize({ width, height }) {
    const { deviceScaleFactor = 1, isMobile } = this.#context.options;
    this.#viewport = { width, height };
    await this.send("Emulation.setDeviceMetricsOverride", {
      width, height, deviceScaleFactor, mobile: !!isMobile,
    });
  }
  #media = {};
  async emulateMedia({ media, colorScheme, reducedMotion } = {}) {
    if (media !== undefined) this.#media.media = media ?? "";
    if (colorScheme !== undefined) this.#media.scheme = colorScheme ?? "";
    if (reducedMotion !== undefined) this.#media.motion = reducedMotion ?? "";
    const { media: type = "", scheme = "", motion = "" } = this.#media;
    await this.send("Emulation.setEmulatedMedia", {
      media: type,
      features: [
        { name: "prefers-color-scheme", value: scheme },
        { name: "prefers-reduced-motion", value: motion },
      ],
    });
  }
  async emulateVisionDeficiency(type = "none") {
    const known = ["none", "blurredVision", "achromatopsia", "deuteranopia", "protanopia", "tritanopia"];
    if (!known.includes(type)) {
      throw new Error(`emulateVisionDeficiency(): "${type}" is none of ${known.join(", ")}`);
    }
    await this.send("Emulation.setEmulatedVisionDeficiency", { type });
  }
  async throttleCPU({ rate }) {
    await this.send("Emulation.setCPUThrottlingRate", { rate });
  }
  #network = {};
  // `latency` in ms, `download` and `upload` in bytes/s; below 0: no limit.
  async throttleNetwork({ latency = 0, download = -1, upload = -1 } = {}) {
    this.#network = { latency, download, upload };
    await this.send("Network.emulateNetworkConditions", {
      offline: !!this.#context.options.offline,
      latency,
      downloadThroughput: download,
      uploadThroughput: upload,
    });
  }
  async screenshot({ path, type, quality, fullPage, clip, omitBackground } = {}) {
    const format = type ?? (/\.jpe?g$/i.test(path ?? "") ? "jpeg" : "png");
    if (fullPage) {
      const { cssContentSize } = await this.send("Page.getLayoutMetrics");
      clip = { ...cssContentSize, x: 0, y: 0 };
    }
    const background = (color) => this.send("Emulation.setDefaultBackgroundColorOverride", { color });
    if (omitBackground) await background({ r: 0, g: 0, b: 0, a: 0 });
    const { data } = await this.send("Page.captureScreenshot", {
      format,
      quality: format === "jpeg" ? quality ?? 80 : undefined,
      clip: clip && { x: clip.x, y: clip.y, width: clip.width, height: clip.height, scale: 1 },
      captureBeyondViewport: !!fullPage,
    });
    if (omitBackground) await background(undefined);
    if (path !== undefined) __loadr_save_image(String(path), data);
    const bytes = __loadr_b64decode(data, "std", true);
    return bytes.buffer ?? bytes;
  }
  static {
    for (const name of ON_FRAME) {
      this.prototype[name] = function (...args) {
        return this.#main[name](...args);
      };
    }
  }
}
const parseJson = (text) => {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
};
const initScript = (script, argument) => {
  if (typeof script === "function") return `(${script})(${JSON.stringify(argument) ?? ""})`;
  if (typeof script === "string") return script;
  if (typeof script?.content === "string") return script.content;
  throw new TypeError("addInitScript() takes a function, code, or { content }");
};

// ----- browser and its contexts ----------------------------------------------------------------------
class BrowserContext {
  #chrome;
  #id;
  #pages = new Set();
  #listeners = new Set();
  constructor(chrome, id, options) {
    this.#chrome = chrome;
    this.#id = id;
    this.options = { ...options };
    this.timeouts = {};
    this.scripts = [];
    this.routes = [];
    this.opened = new Set();
  }
  // Remember the site of an address that the script opens.
  opens(address) {
    if (!URL.canParse(address)) return;
    const { origin, protocol, port } = new URL(address);
    this.opened.add(origin);
    // It may well redirect to its secure version.
    if (protocol === "http:" && !port) this.opened.add(origin.replace("http:", "https:"));
  }
  static async create(chrome, options = {}) {
    const { proxy } = options;
    if (proxy && !proxy.server) throw new Error("newContext(): `proxy` needs a `server`");
    const { browserContextId } = await chrome.send("Target.createBrowserContext", {
      disposeOnDetach: true,
      proxyServer: proxy?.server,
      proxyBypassList: proxy?.bypass,
    });
    const context = new BrowserContext(chrome, browserContextId, options);
    if (options.permissions) await context.grantPermissions(options.permissions);
    return context;
  }
  get id() {
    return this.#id;
  }
  browser() {
    return this.#chrome.owner;
  }
  pages() {
    return [...this.#pages];
  }
  gone(page) {
    this.#pages.delete(page);
  }
  async #add(targetId, opener) {
    const page = await Page.attach(this.#chrome, this, targetId, opener);
    this.#pages.add(page);
    this.#chrome.pages.set(targetId, page);
    for (const listener of [...this.#listeners]) listener(page);
    return page;
  }
  async newPage() {
    const target = { url: "about:blank", browserContextId: this.#id };
    const { targetId } = await this.#chrome.send("Target.createTarget", target);
    return this.#add(targetId);
  }
  // A page opened a window.
  // shortcut: its first request may leave before routes and credentials apply. Chrome
  // can only hold windows back for all contexts at once, other users' included.
  async popup({ targetId, openerId }) {
    const opener = this.#chrome.pages.get(openerId);
    const page = await this.#add(targetId, opener);
    opener?.emit("popup", page);
  }
  on(name, listener) {
    if (name !== "page") throw new Error(`browser contexts have no "${name}" event`);
    this.#listeners.add(listener);
    return this;
  }
  off(name, listener) {
    this.#listeners.delete(listener);
    return this;
  }
  async waitForEvent(name, options) {
    const { predicate = () => true, timeout } =
      typeof options === "function" ? { predicate: options } : options ?? {};
    const limit = milliseconds(timeout) ?? this.timeouts.any ?? TIMEOUT;
    let listener;
    try {
      return await new Promise((resolve, reject) => {
        listener = (page) => predicate(page) && resolve(page);
        this.on(name, listener);
        setTimeout(() => reject(timeoutError(`waitForEvent("${name}"): timed out`)), limit);
      });
    } finally {
      this.off(name, listener);
    }
  }
  setDefaultTimeout(timeout) {
    this.timeouts.any = timeout;
  }
  setDefaultNavigationTimeout(timeout) {
    this.timeouts.navigation = timeout;
  }
  async addInitScript(script, argument) {
    this.scripts.push(initScript(script, argument));
    await Promise.all(this.pages().map((page) => page.addInitScript(this.scripts.at(-1))));
  }
  async #refresh(options) {
    Object.assign(this.options, options);
    await Promise.all(this.pages().map((page) => page.applyContext()));
  }
  async setGeolocation(geolocation) {
    await this.#refresh({ geolocation });
  }
  async setOffline(offline) {
    await this.#refresh({ offline: !!offline });
  }
  async setHTTPCredentials(httpCredentials) {
    this.options.httpCredentials = httpCredentials ?? undefined;
    await Promise.all(this.pages().map((page) => page.updateRoutes()));
  }
  async route(url, handler) {
    this.routes.unshift({ url, handler, matches: urlMatcher(url) });
    await Promise.all(this.pages().map((page) => page.updateRoutes()));
  }
  async unroute(url, handler) {
    this.routes = this.routes.filter((route) => route.url !== url || (handler && route.handler !== handler));
    await Promise.all(this.pages().map((page) => page.updateRoutes()));
  }
  async grantPermissions(permissions, { origin } = {}) {
    const names = { "clipboard-read": "clipboardReadWrite", "clipboard-write": "clipboardSanitizedWrite" };
    await this.#chrome.send("Browser.grantPermissions", {
      browserContextId: this.#id,
      origin,
      permissions: permissions.map(
        (name) => names[name] ?? name.replace(/-(.)/g, (_, letter) => letter.toUpperCase())
      ),
    });
  }
  async clearPermissions() {
    await this.#chrome.send("Browser.resetPermissions", { browserContextId: this.#id });
  }
  async cookies(...urls) {
    const { cookies } = await this.#chrome.send("Storage.getCookies", { browserContextId: this.#id });
    const wanted = urls.flat().map((url) => new URL(url));
    const fits = ({ domain, path, secure }) => ({ hostname, pathname, protocol }) =>
      (domain[0] === "." ? `.${hostname}`.endsWith(domain) : hostname === domain) &&
      (pathname === path || pathname.startsWith(path.endsWith("/") ? path : `${path}/`)) &&
      (!secure || protocol === "https:" || hostname === "localhost");
    return cookies
      .filter((cookie) => !wanted.length || wanted.some(fits(cookie)))
      .map(({ name, value, domain, path, expires, httpOnly, secure, sameSite = "" }) => ({
        name, value, domain, path, expires, httpOnly, secure, sameSite,
      }));
  }
  async addCookies(cookies) {
    for (const { name, value, url, domain, path } of cookies) {
      if (!name || value === undefined) throw new Error("addCookies(): needs a name and a value");
      if (!url && !(domain && path)) throw new Error("addCookies(): needs url, or domain and path");
    }
    await this.#chrome.send("Storage.setCookies", {
      browserContextId: this.#id,
      cookies: cookies.map(({ sameSite, ...cookie }) => ({
        ...cookie,
        value: String(cookie.value),
        sameSite: sameSite || undefined,
      })),
    });
  }
  async clearCookies(filter = {}) {
    const wanted = Object.entries(filter);
    const all = wanted.length ? await this.cookies() : [];
    const keep = all.filter(
      (cookie) =>
        !wanted.every(([key, want]) =>
          want instanceof RegExp ? want.test(cookie[key]) : cookie[key] === want
        )
    );
    await this.#chrome.send("Storage.clearCookies", { browserContextId: this.#id });
    if (keep.length) await this.addCookies(keep);
  }
  async close() {
    for (const page of this.pages()) await page.close();
    this.#chrome.owner.left(this);
    this.#chrome.contexts.delete(this.#id);
    await this.#chrome.send("Target.disposeBrowserContext", { browserContextId: this.#id });
  }
}

// The connection to Chrome. It lasts for one iteration, and so do the contexts.
class Chrome {
  #id;
  #last = 0;
  #calls = new Map();
  #sessions = new Map();
  // For what is not about one page.
  #session;
  #lost;
  pages = new Map();
  contexts = new Map();
  // `address`: of a Chrome that someone else started.
  constructor(owner, address) {
    this.owner = owner;
    this.opened = new Promise((resolve, reject) => {
      this.#id = connect("browser", { address }, {}, false, (kind, value) => {
        if (kind === "text") return this.#receive(JSON.parse(value));
        if (kind === "open") {
          this.#session = value;
          return resolve();
        }
        this.#lost = value ?? "the browser is only there until the iteration ends";
        owner.lost(this);
        for (const call of this.#calls.values()) call.reject(new Error(this.#lost));
        this.#calls.clear();
        for (const page of this.pages.values()) page.ended(this.#lost);
        reject(new Error(this.#lost));
      });
    });
    quietly(this.opened);
    this.ready = this.#start();
    quietly(this.ready);
  }
  async #start() {
    const { product, userAgent } = await this.send("Browser.getVersion");
    this.version = product.split("/")[1];
    // Sites treat headless browsers differently.
    this.userAgent = userAgent.replace("HeadlessChrome", "Chrome");
    await this.send("Target.setDiscoverTargets", { discover: true, filter: [{ type: "page" }] });
  }
  async send(method, params = {}, sessionId) {
    await this.opened;
    if (this.#lost) throw new Error(this.#lost);
    const id = ++this.#last;
    return new Promise((resolve, reject) => {
      this.#calls.set(id, { resolve, reject, method, sessionId });
      const command = { id, method, params, sessionId: sessionId ?? this.#session };
      __loadr_session_send(this.#id, "send", JSON.stringify(command));
    });
  }
  #receive({ id, result, error, method, params, sessionId }) {
    if (id !== undefined) {
      const call = this.#calls.get(id);
      this.#calls.delete(id);
      if (error) call?.reject(new Error(`${call.method}: ${error.message}`));
      else call?.resolve(result);
    } else if (sessionId !== this.#session) {
      this.#sessions.get(sessionId)?.(method, params);
    } else if (method === "Target.targetCreated") {
      const { targetInfo } = params;
      const context = targetInfo.openerId && this.contexts.get(targetInfo.browserContextId);
      if (context) quietly(context.popup(targetInfo));
    } else if (method === "Target.targetDestroyed") {
      this.pages.get(params.targetId)?.ended();
      this.pages.delete(params.targetId);
    }
  }
  leave() {
    __loadr_session_send(this.#id, "leave");
  }
  listen(sessionId, listener) {
    this.#sessions.set(sessionId, listener);
  }
  forget(sessionId, reason) {
    this.#sessions.delete(sessionId);
    for (const [id, call] of this.#calls) {
      if (call.sessionId !== sessionId) continue;
      this.#calls.delete(id);
      call.reject(new Error(reason));
    }
  }
}

class Browser {
  #address;
  #chrome;
  // The context that `newPage()` uses.
  #current;
  #closed = false;
  constructor(address) {
    this.#address = address;
  }
  async #running() {
    if (this.#closed) throw new Error("the browser is closed");
    const chrome = (this.#chrome ??= new Chrome(this, this.#address));
    await chrome.ready;
    return chrome;
  }
  static async connect(address) {
    const browser = new Browser(address);
    await browser.#running();
    return browser;
  }
  lost(chrome) {
    if (this.#chrome !== chrome) return;
    this.#chrome = this.#current = undefined;
    this.#closed = this.#address !== undefined;
  }
  left(context) {
    if (this.#current === context) this.#current = undefined;
  }
  async newContext(options) {
    const chrome = await this.#running();
    const context = await BrowserContext.create(chrome, options);
    chrome.contexts.set(context.id, context);
    this.#current = context;
    return context;
  }
  async newPage(options) {
    if (options || !this.#current) await this.newContext(options);
    return this.#current.newPage();
  }
  context() {
    return this.#current ?? null;
  }
  async closeContext() {
    if (!this.#current) throw new Error("closeContext(): there is no context");
    await this.#current.close();
  }
  // Closes the pages. A browser that someone else started goes on without them.
  async close() {
    const chrome = this.#chrome;
    if (!chrome) return;
    for (const context of [...chrome.contexts.values()]) await context.close();
    if (this.#address === undefined) return;
    this.lost(chrome);
    chrome.leave();
  }
  isConnected() {
    return !!this.#chrome;
  }
  version() {
    return this.#chrome?.version ?? "";
  }
  userAgent() {
    return this.#chrome?.userAgent ?? "";
  }
}

const bundle = {};
__loadr_bundle("devices", undefined, undefined, bundle);
const recorder = (...args) => {
  const module = {};
  __loadr_bundle("recorder", { pageLibrary }, undefined, module);
  return module.exports(...args);
};
const devices = bundle.exports;

module.exports = {
  browser: new Browser(),
  recorder,
  chromium: {
    async connectOverCDP(address) {
      if (!/^wss?:\/\//.test(address)) {
        throw new Error("connectOverCDP(): the address must start with ws:// or wss://");
      }
      return Browser.connect(String(address));
    },
  },
  devices,
  networkProfiles: {
    "No Throttling": { latency: 0, download: -1, upload: -1 },
    "Slow 3G": { latency: 2000, download: 50_000, upload: 50_000 },
    "Fast 3G": { latency: 562.5, download: 180_000, upload: 84_375 },
  },
};
module.exports.default = module.exports;
