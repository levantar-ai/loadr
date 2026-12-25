"use strict";
// V8-only additions to the prelude: what npm packages expect to find, and
// CommonJS on top of __loadr_resolve/__loadr_read.
(function () {
  globalThis.global ??= globalThis;
  // Enough for the ubiquitous `process.env.NODE_ENV` checks in npm packages.
  globalThis.process ??= { env: __ENV };
  globalThis.crypto.getRandomValues = (array) => {
    const bytes = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
    bytes.set(__loadr_random_bytes(array.byteLength));
    return array;
  };

  const cache = new Map();
  const load = (path) => {
    if (cache.has(path)) return cache.get(path).exports;
    const module = { exports: {}, id: path, filename: path };
    cache.set(path, module);
    try {
      const source = __loadr_read(path);
      if (path.endsWith(".json")) {
        module.exports = JSON.parse(source);
      } else {
        const run = (0, eval)(
          `(function (exports, require, module, __filename, __dirname) {${source}\n})\n//# sourceURL=${path}`
        );
        const require = (name) =>
          /^(node:)?buffer$/.test(name)
            ? __loadr_node_buffer()
            : load(__loadr_resolve(String(name), path));
        const dir = path.replace(/[\\/][^\\/]*$/, "");
        run.call(module.exports, module.exports, require, module, path, dir);
      }
    } catch (e) {
      cache.delete(path);
      throw e;
    }
    return module.exports;
  };
  globalThis.__loadr_require = load;
})();
