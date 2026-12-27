"use strict";
// CommonJS for the V8 engine, on top of __loadr_resolve/__loadr_load.
(function () {
  const cache = new Map();
  const load = (path) => {
    if (cache.has(path)) return cache.get(path).exports;
    const module = { exports: {}, id: path, filename: path };
    cache.set(path, module);
    try {
      const require = (name) =>
        __loadr_node_module(String(name)) ?? load(__loadr_resolve(String(name), path));
      const dir = path.replace(/[\\/][^\\/]*$/, "");
      const text = __loadr_load(path, module.exports, require, module, path, dir);
      if (text !== undefined) module.exports = JSON.parse(text);
    } catch (e) {
      cache.delete(path);
      throw e;
    }
    return module.exports;
  };
  globalThis.__loadr_require = load;
  const toUrl = (path) =>
    /^https?:/.test(path)
      ? path
      : `file://${encodeURI(path.replaceAll("\\", "/").replace(/^(?=[a-z]:)/i, "/"))}`
          .replaceAll("?", "%3F")
          .replaceAll("#", "%23");
  globalThis.__loadr_describe_module = (meta, path) => {
    meta.url = toUrl(path);
    if (meta.url !== path) {
      meta.filename = path;
      meta.dirname = path.replace(/[\\/][^\\/]*$/, "");
    }
    meta.resolve = (name) => {
      name = String(name);
      if (/^\.{0,2}\//.test(name) || URL.canParse(name)) return new URL(name, meta.url).href;
      return __loadr_node_module(name) ? name : toUrl(__loadr_resolve(name, path));
    };
  };
})();
