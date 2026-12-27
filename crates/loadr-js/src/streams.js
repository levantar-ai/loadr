// Streams and Blob as in browsers and Node (https://streams.spec.whatwg.org), without
// byte streams. Rust runs this as the body of a function, on first use.
"use strict";
const deferred = () => {
  const it = Promise.withResolvers();
  // Whoever does not look at `closed` or `ready` need not handle its rejection.
  it.promise.catch(() => {});
  return it;
};
const settled = (promise, value) => {
  const it = deferred();
  it[promise](value);
  return it;
};
const attempt = (fn, self, ...args) => {
  try {
    return Promise.resolve(fn?.apply(self, args));
  } catch (e) {
    return Promise.reject(e);
  }
};
const needLater = (condition, message) =>
  condition ? undefined : Promise.reject(new TypeError(message));
const need = (condition, message) => {
  if (!condition) throw new TypeError(message);
};
const strategyOf = (strategy, standard) => {
  const { highWaterMark = standard, size = () => 1 } = strategy ?? {};
  if (!(Number(highWaterMark) >= 0)) throw new RangeError("highWaterMark must be 0 or more");
  need(typeof size === "function", "size must be a function");
  return { highWaterMark: Number(highWaterMark), size };
};
class CountQueuingStrategy {
  constructor({ highWaterMark }) {
    this.highWaterMark = highWaterMark;
  }
  size() {
    return 1;
  }
}
class ByteLengthQueuingStrategy extends CountQueuingStrategy {
  size(chunk) {
    return chunk.byteLength;
  }
}

// Chunks that wait, and how much they count for.
class Queue {
  #items = [];
  #strategy;
  total = 0;
  constructor(strategy) {
    this.#strategy = strategy;
  }
  get length() {
    return this.#items.length;
  }
  get space() {
    return this.#strategy.highWaterMark - this.total;
  }
  push(chunk) {
    const size = Number((0, this.#strategy.size)(chunk));
    if (!(size >= 0 && size < Infinity)) throw new RangeError("the size of a chunk is not valid");
    this.#items.push([chunk, size]);
    this.total += size;
  }
  shift() {
    const [chunk, size] = this.#items.shift();
    this.total = this.#items.length ? this.total - size : 0;
    return chunk;
  }
  clear() {
    this.#items = [];
    this.total = 0;
  }
}

// ----- reading ----------------------------------------------------------------------
// What a stream, its reader and its controller share.
class ReadableState {
  status = "readable";
  closed = deferred();
  waiting = [];
  closing = false;
  started = false;
  pulling = false;
  again = false;
  constructor(source, strategy) {
    this.source = source;
    this.queue = new Queue(strategy);
    this.controller = new ReadableStreamDefaultController(this);
    const failed = (reason) => this.error(reason);
    const begun = source.start?.(this.controller);
    Promise.resolve(begun).then(() => {
      this.started = true;
      this.pull();
    }, failed);
  }
  get open() {
    return this.status === "readable" && !this.closing;
  }
  get space() {
    if (this.status === "errored") return null;
    return this.status === "closed" ? 0 : this.queue.space;
  }
  pull() {
    if (!this.started || !this.open || !(this.waiting.length || this.queue.space > 0)) return;
    if (this.pulling) {
      this.again = true;
      return;
    }
    this.pulling = true;
    attempt(this.source.pull, this.source, this.controller).then(
      () => {
        this.pulling = false;
        if (!this.again) return;
        this.again = false;
        this.pull();
      },
      (reason) => this.error(reason)
    );
  }
  enqueue(chunk) {
    need(this.open, "the stream is closed");
    if (this.waiting.length) {
      this.waiting.shift().resolve({ value: chunk, done: false });
    } else {
      try {
        this.queue.push(chunk);
      } catch (e) {
        this.error(e);
        throw e;
      }
    }
    this.pull();
  }
  finish() {
    this.status = "closed";
    this.closed.resolve();
    for (const { resolve } of this.waiting.splice(0)) resolve({ value: undefined, done: true });
  }
  error(reason) {
    if (this.status !== "readable") return;
    this.status = "errored";
    this.reason = reason;
    this.queue.clear();
    this.closed.reject(reason);
    for (const { reject } of this.waiting.splice(0)) reject(reason);
  }
  read() {
    if (this.queue.length) {
      const value = this.queue.shift();
      if (this.closing && !this.queue.length) this.finish();
      else this.pull();
      return Promise.resolve({ value, done: false });
    }
    if (this.status === "closed") return Promise.resolve({ value: undefined, done: true });
    if (this.status === "errored") return Promise.reject(this.reason);
    const result = Promise.withResolvers();
    this.waiting.push(result);
    this.pull();
    return result.promise;
  }
  async cancel(reason) {
    if (this.status === "errored") throw this.reason;
    if (this.status === "closed") return;
    this.queue.clear();
    this.finish();
    await this.source.cancel?.(reason);
  }
}
class ReadableStreamDefaultController {
  #state;
  constructor(state) {
    this.#state = state;
  }
  get desiredSize() {
    return this.#state.space;
  }
  enqueue(chunk) {
    this.#state.enqueue(chunk);
  }
  close() {
    const state = this.#state;
    need(state.open, "the stream is closed already");
    state.closing = true;
    if (!state.queue.length) state.finish();
  }
  error(reason) {
    this.#state.error(reason);
  }
}
class ReadableStreamDefaultReader {
  #state;
  #closed;
  constructor(stream) {
    this.#state = ReadableStream.lock(stream, this);
    this.#closed = this.#state.closed;
  }
  get closed() {
    return this.#closed.promise;
  }
  read() {
    return needLater(this.#state, "the reader has been released") ?? this.#state.read();
  }
  async cancel(reason) {
    need(this.#state, "the reader has been released");
    return this.#state.cancel(reason);
  }
  releaseLock() {
    if (!this.#state) return;
    const released = new TypeError("the reader has been released");
    for (const { reject } of this.#state.waiting.splice(0)) reject(released);
    this.#closed = settled("reject", released);
    this.#state.reader = undefined;
    this.#state = undefined;
  }
}
class ReadableStream {
  #state;
  constructor(source, strategy) {
    source ??= {};
    if (source.type !== undefined) {
      throw new RangeError(`streams of type "${source.type}" are not supported`);
    }
    this.#state = new ReadableState(source, strategyOf(strategy, 1));
  }
  static lock(stream, reader) {
    need(stream instanceof ReadableStream, "a reader needs a ReadableStream");
    need(!stream.locked, "the stream is locked to a reader");
    stream.#state.reader = reader;
    return stream.#state;
  }
  static from(items) {
    const iterator = items[Symbol.asyncIterator]?.() ?? items[Symbol.iterator]();
    return new ReadableStream(
      {
        async pull(controller) {
          const { value, done } = await iterator.next();
          if (done) controller.close();
          else controller.enqueue(await value);
        },
        cancel: (reason) => iterator.return?.(reason),
      },
      { highWaterMark: 0 }
    );
  }
  get locked() {
    return !!this.#state.reader;
  }
  async cancel(reason) {
    need(!this.locked, "the stream is locked to a reader");
    return this.#state.cancel(reason);
  }
  getReader({ mode } = {}) {
    need(mode === undefined, `readers of mode "${mode}" are not supported`);
    return new ReadableStreamDefaultReader(this);
  }
  tee() {
    const reader = this.getReader();
    const controllers = [];
    const reasons = [];
    const cancelled = deferred();
    let reading;
    const pull = () =>
      (reading ??= reader.read().then(({ value, done }) => {
        reading = undefined;
        controllers.forEach((controller, i) => {
          if (i in reasons) return;
          if (done) controller.close();
          else controller.enqueue(value);
        });
        if (done) cancelled.resolve();
      }));
    const branch = (i) =>
      new ReadableStream({
        start: (controller) => void (controllers[i] = controller),
        pull,
        cancel(reason) {
          reasons[i] = reason;
          if (0 in reasons && 1 in reasons) cancelled.resolve(reader.cancel(reasons));
          return cancelled.promise;
        },
      });
    const branches = [branch(0), branch(1)];
    reader.closed.catch((reason) => {
      for (const controller of controllers) controller.error(reason);
      cancelled.resolve();
    });
    return branches;
  }
  async pipeTo(target, { preventClose, preventAbort, preventCancel, signal } = {}) {
    const reader = this.getReader();
    const writer = target.getWriter();
    try {
      for (;;) {
        signal?.throwIfAborted();
        await writer.ready;
        const { value, done } = await reader.read().catch(async (reason) => {
          if (!preventAbort) await writer.abort(reason);
          throw reason;
        });
        if (done) break;
        writer.write(value).catch(() => {});
      }
      if (!preventClose) await writer.close();
    } catch (reason) {
      if (signal?.aborted && !preventAbort) await writer.abort(reason);
      if (!preventCancel) await reader.cancel(reason).catch(() => {});
      throw reason;
    } finally {
      reader.releaseLock();
      writer.releaseLock();
    }
  }
  pipeThrough({ readable, writable }, options) {
    this.pipeTo(writable, options).catch(() => {});
    return readable;
  }
  async *values({ preventCancel } = {}) {
    const reader = this.getReader();
    let finished = false;
    try {
      for (;;) {
        const { value, done } = await reader.read().catch((reason) => {
          finished = true;
          throw reason;
        });
        finished = done;
        if (done) return;
        yield value;
      }
    } finally {
      if (!finished && !preventCancel) await reader.cancel();
      reader.releaseLock();
    }
  }
  [Symbol.asyncIterator](options) {
    return this.values(options);
  }
}

// ----- writing ----------------------------------------------------------------------
const CLOSE = Symbol("close");
class WritableState {
  status = "writable";
  closed = deferred();
  ready = settled("resolve");
  results = [];
  busy = true;
  closing = false;
  constructor(sink, strategy) {
    this.sink = sink;
    this.queue = new Queue(strategy);
    this.controller = new WritableStreamDefaultController(this);
    const begun = sink.start?.(this.controller);
    Promise.resolve(begun).then(
      () => {
        this.busy = false;
        this.next();
      },
      (reason) => {
        this.busy = false;
        this.error(reason);
      }
    );
    this.updateReady();
  }
  get space() {
    if (this.status === "errored") return null;
    return this.status === "closed" ? 0 : this.queue.space;
  }
  updateReady() {
    const full = this.status === "writable" && !this.closing && this.queue.space <= 0;
    if (full && this.isReady !== false) this.ready = deferred();
    if (!full && this.isReady === false) this.ready.resolve();
    this.isReady = !full;
  }
  // One chunk at a time, in order.
  next() {
    if (this.busy || this.status !== "writable") return;
    if (!this.results.length) return;
    this.busy = true;
    const result = this.results[0];
    const last = result.chunk === CLOSE;
    const work = last
      ? attempt(this.sink.close, this.sink)
      : attempt(this.sink.write, this.sink, result.chunk, this.controller);
    work.then(
      () => {
        this.busy = false;
        this.results.shift();
        if (last) this.finish();
        else if (this.status === "writable") this.queue.shift();
        result.resolve();
        this.updateReady();
        this.abandon?.();
        this.next();
      },
      (reason) => {
        this.busy = false;
        this.results.shift();
        result.reject(reason);
        this.error(reason);
        this.abandon?.();
      }
    );
  }
  finish() {
    if (this.status !== "writable") return;
    this.status = "closed";
    this.closed.resolve();
  }
  error(reason) {
    if (this.status !== "writable") return;
    this.status = "errored";
    this.reason = reason;
    // What the sink is busy with settles by itself.
    for (const { reject } of this.results.splice(this.busy ? 1 : 0)) reject(reason);
    this.queue.clear();
    if (this.isReady === false) this.ready.reject(reason);
    else this.ready = settled("reject", reason);
    this.closed.reject(reason);
  }
  add(chunk) {
    if (this.status === "errored" && chunk !== CLOSE) return Promise.reject(this.reason);
    if (this.status !== "writable" || this.closing) {
      return Promise.reject(new TypeError("the stream is closed"));
    }
    if (chunk === CLOSE) {
      this.closing = true;
    } else {
      try {
        this.queue.push(chunk);
      } catch (e) {
        this.error(e);
        return Promise.reject(e);
      }
    }
    const result = { chunk, ...deferred() };
    this.results.push(result);
    this.updateReady();
    this.next();
    return result.promise;
  }
  async abort(reason) {
    if (this.status !== "writable") return;
    this.controller.stop(reason);
    this.error(reason);
    if (this.busy && this.results.length) await new Promise((resolve) => (this.abandon = resolve));
    await this.sink.abort?.(reason);
  }
}
class WritableStreamDefaultController {
  #state;
  #abort;
  constructor(state) {
    this.#state = state;
  }
  get signal() {
    this.#abort ??= new AbortController();
    return this.#abort.signal;
  }
  stop(reason) {
    this.#abort?.abort(reason);
  }
  error(reason) {
    this.#state.error(reason);
  }
}
class WritableStreamDefaultWriter {
  #state;
  #released;
  constructor(stream) {
    this.#state = WritableStream.lock(stream, this);
  }
  #use() {
    need(this.#state, "the writer has been released");
    return this.#state;
  }
  get closed() {
    return (this.#state?.closed ?? this.#released).promise;
  }
  get ready() {
    return (this.#state?.ready ?? this.#released).promise;
  }
  get desiredSize() {
    return this.#use().space;
  }
  write(chunk) {
    return needLater(this.#state, "the writer has been released") ?? this.#state.add(chunk);
  }
  close() {
    return this.write(CLOSE);
  }
  async abort(reason) {
    return this.#use().abort(reason);
  }
  releaseLock() {
    if (!this.#state) return;
    this.#released = settled("reject", new TypeError("the writer has been released"));
    this.#state.writer = undefined;
    this.#state = undefined;
  }
}
class WritableStream {
  #state;
  constructor(sink, strategy) {
    sink ??= {};
    if (sink.type !== undefined) throw new RangeError(`the type "${sink.type}" is not valid`);
    this.#state = new WritableState(sink, strategyOf(strategy, 1));
  }
  static lock(stream, writer) {
    need(stream instanceof WritableStream, "a writer needs a WritableStream");
    need(!stream.locked, "the stream is locked to a writer");
    stream.#state.writer = writer;
    return stream.#state;
  }
  get locked() {
    return !!this.#state.writer;
  }
  async close() {
    need(!this.locked, "the stream is locked to a writer");
    return this.#state.add(CLOSE);
  }
  async abort(reason) {
    need(!this.locked, "the stream is locked to a writer");
    return this.#state.abort(reason);
  }
  getWriter() {
    return new WritableStreamDefaultWriter(this);
  }
}
class TransformStream {
  constructor(transformer = {}, writableStrategy, readableStrategy) {
    let output;
    // The writer waits until someone wants to read.
    let wanted = deferred();
    const controller = {
      get desiredSize() {
        return output.desiredSize;
      },
      enqueue: (chunk) => output.enqueue(chunk),
      error: (reason) => {
        output.error(reason);
        input.error(reason);
      },
      terminate: () => {
        output.close();
        input.error(new TypeError("the transform stream has ended"));
      },
    };
    let input;
    this.readable = new ReadableStream(
      {
        start: (it) => void (output = it),
        pull: () => wanted.resolve(),
        cancel: async (reason) => {
          input.error(reason);
          wanted.resolve();
          await transformer.cancel?.(reason);
        },
      },
      { highWaterMark: 0, ...readableStrategy }
    );
    const failing = (fn) => async (...args) => {
      try {
        await fn(...args);
      } catch (e) {
        output.error(e);
        throw e;
      }
    };
    this.writable = new WritableStream(
      {
        start: (it) => {
          input = it;
          return transformer.start?.(controller);
        },
        write: failing(async (chunk) => {
          await wanted.promise;
          if (transformer.transform) await transformer.transform(chunk, controller);
          else controller.enqueue(chunk);
          if (!(output.desiredSize > 0)) wanted = deferred();
        }),
        close: failing(async () => {
          await transformer.flush?.(controller);
          output.close();
        }),
        abort: async (reason) => {
          output.error(reason);
          await transformer.cancel?.(reason);
        },
      },
      writableStrategy
    );
  }
}

// ----- Blob -------------------------------------------------------------------------
class Blob {
  #bytes;
  #type;
  constructor(parts = [], { type = "" } = {}) {
    need(typeof parts === "object" && parts?.[Symbol.iterator], "Blob takes a list of parts");
    const chunks = [...parts].map((part) => {
      if (part instanceof Blob) return part.#bytes;
      if (part instanceof ArrayBuffer) return new Uint8Array(part);
      if (ArrayBuffer.isView(part)) {
        return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
      }
      return __loadr_utf8_encode(String(part));
    });
    this.#bytes = new Uint8Array(chunks.reduce((size, { length }) => size + length, 0));
    let at = 0;
    for (const chunk of chunks) {
      this.#bytes.set(chunk, at);
      at += chunk.length;
    }
    type = String(type);
    this.#type = /^[\x20-\x7e]*$/.test(type) ? type.toLowerCase() : "";
  }
  // Its own bytes at once, for the WebSocket.
  static raw(blob) {
    return blob.#bytes;
  }
  get size() {
    return this.#bytes.length;
  }
  get type() {
    return this.#type;
  }
  async bytes() {
    return this.#bytes.slice();
  }
  async arrayBuffer() {
    return this.#bytes.slice().buffer;
  }
  async text() {
    return __loadr_utf8_decode(this.#bytes);
  }
  slice(start, end, type) {
    return new Blob([this.#bytes.subarray(start, end)], { type });
  }
  stream() {
    let at = 0;
    return new ReadableStream({
      pull: (controller) => {
        if (at < this.size) controller.enqueue(this.#bytes.slice(at, (at += 65536)));
        if (at >= this.size) controller.close();
      },
    });
  }
}
Object.defineProperty(Blob.prototype, Symbol.toStringTag, { value: "Blob" });

module.exports = {
  ReadableStream,
  ReadableStreamDefaultReader,
  ReadableStreamDefaultController,
  WritableStream,
  WritableStreamDefaultWriter,
  WritableStreamDefaultController,
  TransformStream,
  CountQueuingStrategy,
  ByteLengthQueuingStrategy,
  Blob,
};
