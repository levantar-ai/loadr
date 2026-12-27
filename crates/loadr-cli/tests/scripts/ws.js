import { WebSocket, connect } from 'loadr/ws';
import { check } from 'loadr';

export const options = {
  vus: 2,
  iterations: 4,
  thresholds: {
    checks: ['rate==1', 'count==48'],
    ws_sessions: ['count==16'],
    ws_connecting: ['max>0'],
    'ws_sessions{kind:blocking}': ['count==4'],
  },
};

const blocking = (url) => {
  const got = [];
  const response = connect(url, { tags: { kind: 'blocking' } }, (socket) => {
    socket.on('open', () => socket.send('one'));
    socket.on('message', (message) => {
      got.push(message);
      if (got.length < 3) socket.send('again');
      else socket.close();
    });
    socket.on('close', (code) => got.push(code));
    socket.setTimeout(() => socket.close(), 3000);
  });
  check(response, {
    'was upgraded': (r) => r.status === 101,
    'talked until it was closed': () => got.join() === 'one,again,again,1000',
  });
};

export default function () {
  const url = __ENV.WS;
  blocking(url);

  // The iteration lasts until these are closed.
  const ws = new WebSocket(url);
  let messages = 0;
  ws.binaryType = 'arraybuffer';
  ws.onopen = () => {
    for (let i = 0; i < 5; i++) ws.send(`m${i}`);
    ws.send(new Uint8Array([1, 2, 3]));
    ws.ping('hi');
  };
  ws.addEventListener('message', ({ data }) => {
    messages++;
    if (data instanceof ArrayBuffer) {
      check(data, { 'binary comes back': (data) => new Uint8Array(data)[2] === 3 });
    }
    if (messages === 6) setTimeout(() => ws.close(), 20);
  });
  ws.onpong = () => check(null, { 'ping is answered': () => true });
  ws.onclose = (event) =>
    check(event, {
      'every message came back': () => messages === 6,
      'closed cleanly': (event) => event.code === 1000 && event.wasClean,
      'nothing is left to send': () => ws.bufferedAmount === 0,
    });

  const dropped = new WebSocket(url);
  let failed = false;
  dropped.onopen = () => dropped.send('hang-up');
  dropped.onerror = () => (failed = true);
  dropped.onclose = (event) =>
    check(event, {
      'a lost connection is an error': () => failed,
      'and not a clean end': (event) => event.code === 1006 && !event.wasClean,
    });

  const nobody = new WebSocket('ws://127.0.0.1:1/');
  let refused;
  nobody.onerror = (event) => (refused = event.message ?? event.error);
  nobody.onclose = (event) =>
    check(event, {
      'a refused connection says so': () => /refused|failed/i.test(String(refused)),
      'and is not clean either': (event) => !event.wasClean,
      'state is closed': () => nobody.readyState === WebSocket.CLOSED,
    });
}
