import grpc from 'loadr/grpc';
import { check } from 'loadr';

const client = new grpc.Client();
const reflect = !!__ENV.REFLECT;
if (!reflect) client.load(['.'], 'echo.proto');

export const options = {
  vus: 2,
  iterations: 4,
  thresholds: {
    checks: ['rate==1', 'count==40'],
    'grpc_reqs{kind:single}': ['count==4'],
    grpc_req_duration: ['max>0'],
  },
};

const thrown = (run) => {
  try {
    run();
  } catch (error) {
    return String(error);
  }
};
const ECHO = 'loadr.test.Echo';

export default async function () {
  if (__ITER === 0) client.connect(__ENV.GRPC, { plaintext: true, reflect, timeout: '5s' });
  const single = client.invoke(`${ECHO}/UnaryEcho`, { message: 'hi' }, {
    metadata: { 'x-a': 'b' },
    tags: { kind: 'single' },
  });
  check(single, {
    'status is OK': (r) => r.status === grpc.StatusOK,
    'message comes back': (r) => r.message.message === 'hi',
    'fields at their default are listed': (r) => r.message.index === 0,
  });
  const failed = client.invoke(`${ECHO}/UnaryEcho`, { message: 'error' });
  check(failed, {
    'an error is a status': (r) =>
      r.status === grpc.StatusInvalidArgument && /asked for/.test(r.error.message),
  });
  const both = await Promise.all(
    [1, 2].map((i) => client.asyncInvoke(`${ECHO}/UnaryEcho`, { message: `a${i}` }))
  );
  check(both, { 'async calls answer': (both) => both[1].message.message === 'a2' });
  check(null, {
    'unknown methods are named': () => /no method/.test(thrown(() => client.invoke(`${ECHO}/Nope`, {}))),
    'unknown fields are named': () =>
      /nope/.test(thrown(() => client.invoke(`${ECHO}/UnaryEcho`, { nope: 1 }))),
  });

  const echoed = [];
  await new Promise((resolve) => {
    const stream = new grpc.Stream(client, `${ECHO}/BidiEcho`);
    stream.on('data', ({ message }) => echoed.push(message));
    stream.on('end', resolve);
    for (let i = 0; i < 3; i++) stream.write({ message: `s${i}` });
    stream.end();
  });
  check(echoed, { 'both sides stream': (echoed) => echoed.join() === 's0,s1,s2' });

  const sum = [];
  await new Promise((resolve) => {
    const stream = new grpc.Stream(client, `${ECHO}/ClientStreamEcho`);
    stream.on('data', (message) => sum.push(message));
    stream.on('end', resolve);
    stream.write({ message: 'x' });
    stream.write({ message: 'y' });
    stream.end();
  });
  check(sum, { 'one answer to many': (sum) => sum.length === 1 });

  // Not awaited: the iteration lasts until the stream has ended.
  const indexes = [];
  const stream = new grpc.Stream(client, `${ECHO}/ServerStreamEcho`);
  stream.on('data', ({ index }) => indexes.push(index));
  stream.on('end', () => check(indexes, { 'many answers to one': (all) => all.length === 3 }));
  stream.write({ message: 'x', repeat: 3 });
  stream.end();
}
