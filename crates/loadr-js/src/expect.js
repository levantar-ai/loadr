// `loadr/expect`: assertions, with the names that Jest and Playwright use for them.
// `exports` has what this needs from `stdlib.js`; the result goes in `module`.
const { check, failTest, milliseconds } = exports;

const MATCHES = Symbol("matches");
const LONGEST = 160;

class ExpectationError extends Error {
  name = "ExpectationError";
}

// ----- showing values -------------------------------------------------------------------
const isPlain = (value) => {
  const proto = Object.getPrototypeOf(value);
  return proto === null || proto === Object.prototype;
};
const describe = (value, depth) => {
  if (typeof value === "string") return JSON.stringify(value);
  if (typeof value === "bigint") return `${value}n`;
  if (typeof value === "function") return value.name || "a function";
  if (typeof value !== "object" || value === null) return String(value);
  if (MATCHES in value || value instanceof RegExp) return String(value);
  if (value instanceof Error) return `${value.name}: ${value.message}`;
  if (value instanceof Date) return isNaN(value) ? "Invalid Date" : value.toISOString();
  if (depth > 3) return "…";
  const list = (items, show) => {
    const some = items.slice(0, 20).map(show);
    return (items.length > some.length ? [...some, "…"] : some).join(", ");
  };
  const inner = (item) => describe(item, depth + 1);
  if (Array.isArray(value)) return `[${list(value, inner)}]`;
  const kind = value.constructor?.name ?? "Object";
  if (value instanceof ArrayBuffer) return `ArrayBuffer(${value.byteLength})`;
  if (ArrayBuffer.isView(value) || value instanceof Set) return `${kind} [${list([...value], inner)}]`;
  const pairs = value instanceof Map ? [...value] : Object.entries(value);
  const text = pairs.length ? `{ ${list(pairs, ([k, v]) => `${String(k)}: ${inner(v)}`)} }` : "{}";
  return isPlain(value) ? text : `${kind} ${text}`;
};
const show = (value) => {
  const text = describe(value, 0);
  return text.length > LONGEST ? `${text.slice(0, LONGEST)}…` : text;
};

// ----- comparing values -----------------------------------------------------------------
const bytesOf = (value) =>
  value instanceof ArrayBuffer
    ? new Uint8Array(value)
    : new Uint8Array(value.buffer, value.byteOffset, value.byteLength);

// Where `got` differs from `want`: `{ path, got, want }`, or `undefined` if it does not.
// `mode` is "equal", "strict" (`undefined` properties and classes count too) or "part"
// (objects may have more properties).
const difference = (got, want, mode, path = "", seen = []) => {
  const here = { path, got, want };
  if (want?.[MATCHES]) return want[MATCHES](got) ? undefined : here;
  if (Object.is(got, want)) return undefined;
  const objects = [got, want].every((value) => typeof value === "object" && value !== null);
  if (!objects) return here;
  // A loop that both have in the same place has been compared already.
  if (seen.some(([a, b]) => a === got && b === want)) return undefined;
  const next = [...seen, [got, want]];
  const inner = (a, b, at) => difference(a, b, mode, path + at, next);

  const tag = (value) => Object.prototype.toString.call(value);
  if (tag(got) !== tag(want)) return here;
  if (mode === "strict" && Object.getPrototypeOf(got) !== Object.getPrototypeOf(want)) return here;
  if (want instanceof Date) return Object.is(+got, +want) ? undefined : here;
  if (want instanceof RegExp) return String(got) === String(want) ? undefined : here;
  if (want instanceof Error) {
    return got.name === want.name && got.message === want.message ? undefined : here;
  }
  if (want instanceof ArrayBuffer || ArrayBuffer.isView(want)) {
    const [a, b] = [bytesOf(got), bytesOf(want)];
    return a.length === b.length && a.every((byte, i) => byte === b[i]) ? undefined : here;
  }
  if (want instanceof Set) {
    const has = (item) => got.has(item) || [...got].some((other) => !inner(other, item, ""));
    return got.size === want.size && [...want].every(has) ? undefined : here;
  }
  if (want instanceof Map) {
    if (got.size !== want.size) return here;
    for (const [key, value] of want) {
      if (!got.has(key)) return here;
      const found = inner(got.get(key), value, `.get(${show(key)})`);
      if (found) return found;
    }
    return undefined;
  }
  if (Array.isArray(want) && got.length !== want.length) return here;
  const own = (object, key) => Object.hasOwn(object, key);
  const keys = new Set(Object.keys(want));
  if (mode !== "part" || Array.isArray(want)) Object.keys(got).forEach((key) => keys.add(key));
  for (const key of keys) {
    const at = Array.isArray(want) ? `[${key}]` : `${path || seen.length ? "." : ""}${key}`;
    if (mode === "strict" && own(got, key) !== own(want, key)) return here;
    const found = inner(got[key], want[key], at);
    if (found) return found;
  }
  return undefined;
};
const equals = (got, want) => !difference(got, want, "equal");

const pathOf = (path) =>
  Array.isArray(path) ? path : String(path).replace(/\[(\w+)\]/g, ".$1").split(".").filter(Boolean);
// The value there in a list, or an empty one.
const valueAt = (object, path) => {
  let value = object;
  for (const key of pathOf(path)) {
    const there =
      value !== null && value !== undefined && (Object.hasOwn(Object(value), key) ||
        (key in Object(value) && !(key in Object.prototype)));
    if (!there) return [];
    value = value[key];
  }
  return [value];
};
const matchesText = (text, want) =>
  want instanceof RegExp ? new RegExp(want.source, want.flags.replace(/[gy]/g, "")).test(text)
    : text.includes(want);

// ----- what holds for a value -----------------------------------------------------------
const compares = (test) => (got, want) => {
  for (const value of [got, want]) {
    if (!["number", "bigint"].includes(typeof value)) {
      throw new TypeError(`expect(): ${show(value)} is not a number`);
    }
  }
  return test(got, want);
};
// Each says whether it holds, or `{ holds, detail }` to explain itself.
const deep = (mode) => (got, want) => {
  const found = difference(got, want, mode);
  if (!found?.path) return !found;
  const { path, got: a, want: b } = found;
  return { holds: false, detail: `at ${path}: received ${show(a)}, expected ${show(b)}` };
};
const matchers = {
  toBe: Object.is,
  toEqual: deep("equal"),
  toStrictEqual: deep("strict"),
  toMatchObject: deep("part"),
  toBeTruthy: (got) => !!got,
  toBeFalsy: (got) => !got,
  toBeNull: (got) => got === null,
  toBeUndefined: (got) => got === undefined,
  toBeDefined: (got) => got !== undefined,
  toBeNaN: Number.isNaN,
  toBeGreaterThan: compares((got, want) => got > want),
  toBeGreaterThanOrEqual: compares((got, want) => got >= want),
  toBeLessThan: compares((got, want) => got < want),
  toBeLessThanOrEqual: compares((got, want) => got <= want),
  toBeCloseTo: (got, want, digits = 2) =>
    Object.is(got, want) || Math.abs(got - want) < 10 ** -digits / 2,
  toBeInstanceOf: (got, want) => got instanceof want,
  toContain: (got, want) => (typeof got === "string" ? got.includes(want) : [...got].includes(want)),
  toContainEqual: (got, want) => [...got].some((item) => equals(item, want)),
  toHaveLength: (got, want) => ({ holds: got?.length === want, detail: `its length is ${got?.length}` }),
  toHaveProperty: (got, path, ...want) => {
    const found = valueAt(got, path);
    return found.length > 0 && (!want.length || equals(found[0], want[0]));
  },
  toMatch: (got, want) => matchesText(String(got), want),
  toThrow: (got, want) => {
    if (typeof got !== "function") throw new TypeError("expect().toThrow() needs a function");
    let error;
    try {
      got();
      return { holds: false, detail: "it did not throw" };
    } catch (thrown) {
      error = thrown;
    }
    const detail = `it threw ${show(error)}`;
    if (want === undefined) return { holds: true, detail };
    if (typeof want === "function") return { holds: error instanceof want, detail };
    const text = String(error?.message ?? error);
    return { holds: matchesText(text, want instanceof Error ? want.message : want), detail };
  },
};

// ----- what comes to hold on a page -----------------------------------------------------
const squeeze = (text) => String(text ?? "").replace(/\s+/g, " ").trim();
const sameText = (got, want) =>
  want instanceof RegExp ? matchesText(got, want) : got === squeeze(want);
const isLocator = (it) => typeof it?.isVisible === "function" && typeof it.count === "function";
const isPage = (it) => typeof it?.title === "function" && typeof it.url === "function";
const state = (method) => [isLocator, (it, options) => it[method](options), (got) => got];
// Of what, how to read it, and whether that will do.
const waiting = {
  toBeVisible: state("isVisible"),
  toBeHidden: state("isHidden"),
  toBeEnabled: state("isEnabled"),
  toBeDisabled: state("isDisabled"),
  toBeEditable: state("isEditable"),
  toBeChecked: state("isChecked"),
  toBeInViewport: state("isInViewport"),
  toHaveText: [isLocator, async (it, o) => squeeze(await it.textContent(o)), sameText],
  toContainText: [isLocator, async (it, o) => squeeze(await it.textContent(o)), matchesText],
  toHaveValue: [isLocator, (it, options) => it.inputValue(options), sameText],
  toHaveCount: [isLocator, (it) => it.count(), Object.is],
  toHaveTitle: [isPage, async (it) => squeeze(await it.title()), sameText],
  toHaveURL: [isPage, (it) => it.url(), sameText],
  toHaveAttribute: [
    isLocator,
    (it, options, name) => it.getAttribute(name, options),
    (got, _, ...want) => got !== null && (!want.length || sameText(got, want[0])),
  ],
};

// ----- expect() -------------------------------------------------------------------------
const assertion = (got, config, negated) => {
  // Report the result: throws if it is not what was asked for, unless `soft`.
  const settle = (name, args, holds, detail) => {
    const pass = holds !== negated;
    if (config.message) check(null, { [config.message]: () => pass });
    if (pass) return;
    const subject = isLocator(got) ? "locator" : isPage(got) ? "page" : show(got);
    const call = `expect(${subject})${negated ? ".not" : ""}.${name}(${args.map(show).join(", ")})`;
    const text = detail && !negated ? `${call}\n${detail}` : call;
    if (!config.soft) throw new ExpectationError(text);
    failTest(text);
    console.error(text);
  };
  const methods = {};
  for (const [name, test] of Object.entries(matchers)) {
    methods[name] = (...args) => {
      const result = test(got, ...args);
      settle(name, args, result.holds ?? result, result.detail);
    };
  }
  for (const [name, [fits, read, test]] of Object.entries(waiting)) {
    methods[name] = (...args) => {
      if (!fits(got)) {
        throw new TypeError(`expect().${name}() needs a page or a locator, not ${show(got)}`);
      }
      return (async () => {
        const end = Date.now() + config.timeout;
        for (;;) {
          let value;
          let error;
          try {
            value = await read(got, { timeout: Math.max(1, end - Date.now()) }, ...args);
          } catch (thrown) {
            error = thrown;
          }
          const holds = !error && test(value, ...args);
          // Without an element there is nothing to say about it, not even `not`.
          const done = !error && holds !== negated;
          if (done || Date.now() >= end) {
            const detail = error ? error.message : `received ${show(value)}`;
            return settle(name, args, done ? holds : negated, detail);
          }
          await new Promise((resolve) => setTimeout(resolve, config.interval));
        }
      })();
    };
  }
  return methods;
};

const like = (name, args, matches) => ({
  [MATCHES]: matches,
  toString: () => `expect.${name}(${args.map(show).join(", ")})`,
});
const kinds = new Map([
  [String, "string"], [Number, "number"], [Boolean, "boolean"], [BigInt, "bigint"],
  [Symbol, "symbol"], [Function, "function"],
]);
const patterns = {
  anything: () => like("anything", [], (got) => got !== null && got !== undefined),
  any: (kind) =>
    like("any", [kind], (got) => typeof got === kinds.get(kind) || got instanceof kind),
  objectContaining: (part) =>
    like("objectContaining", [part], (got) =>
      Object.entries(part).every(([key, want]) => got?.[key] !== undefined && equals(got[key], want))
    ),
  arrayContaining: (items) =>
    like("arrayContaining", [items], (got) =>
      Array.isArray(got) && items.every((want) => got.some((item) => equals(item, want)))
    ),
  stringContaining: (part) =>
    like("stringContaining", [part], (got) => typeof got === "string" && got.includes(part)),
  stringMatching: (want) =>
    like("stringMatching", [want], (got) => typeof got === "string" && matchesText(got, want)),
};

const configured = (config) => {
  const start = (extra) => (got, message) => {
    const all = { ...config, ...extra, message };
    const methods = assertion(got, all, false);
    methods.not = assertion(got, all, true);
    return methods;
  };
  const configure = ({ timeout, interval, soft = config.soft } = {}) =>
    configured({
      soft,
      timeout: milliseconds(timeout) ?? config.timeout,
      interval: milliseconds(interval, "interval") ?? config.interval,
    });
  return Object.assign(start(), { soft: start({ soft: true }), configure, ...patterns });
};

module.exports = { expect: configured({ soft: false, timeout: 5000, interval: 100 }) };
