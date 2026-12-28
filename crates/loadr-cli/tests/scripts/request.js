// Any protocol from a script: a plugin, sockets, DNS and ping.
import { check } from 'loadr';
import { request } from 'loadr/request';

export const options = {
  iterations: 1,
  plugins: ['echo-proto'],
  thresholds: {
    checks: ['rate==1'],
    'echo_proto_reqs{team:payments}': ['count==1'],
    'echo_proto_req_duration': ['max<5000'],
    dns_reqs: ['count==6'],
    'dns_req_duration{status:3}': ['max<5000'],
    ping_reqs: ['count==1'],
    tcp_reqs: ['count==1'],
    // No such type, no such name, and no answer.
    'http_req_failed{proto:dns}': ['rate==0.5'],
  },
};

const thrown = (run) => {
  try {
    run();
  } catch (error) {
    return error.message;
  }
};

export default function () {
  const echo = request('echo-proto://any/where', {
    protocol: 'echo-proto',
    method: 'SEND',
    body: new Uint8Array([0xff, 0x62, 0x61]),
    headers: { 'x-id': '1' },
    tags: { team: 'payments' },
    name: 'echo',
    plugin: { prefix: '${env.HOME}>' },
  });
  check(echo, {
    'the plugin answered': (r) => r.status === 200 && r.error === null && r.duration >= 0,
    // Nothing in a script's texts is a template.
    'text stays as it is': (r) => r.body.startsWith('${env.HOME}>ab'),
    'bytes stay as they are': (r) => new Uint8Array(r.bytes()).at(-1) === 0xff,
    'what the plugin reports': (r) => r.details.prefix_applied === true,
    headers: (r) => r.headers['x-echo-method'] === 'SEND',
  });

  const tcp = request(`tcp://${__ENV.TCP}`, { body: 'hello', socket: { readBytes: 5 } });
  check(tcp, { 'tcp answers': (r) => r.body === 'hello' && r.protocol === 'tcp' });

  const dns = request(`dns://${__ENV.DNS}/example.test`);
  check(dns, {
    'dns answers': (r) => r.status === 0 && r.json()[0].value === '192.0.2.1',
    'dns details': (r) => r.json()[0].type === 'A' && r.json()[0].ttl === 300,
  });
  const mx = request(`dns://${__ENV.DNS}/example.test?type=MX`);
  check(mx, { 'other records': (r) => r.json()[0].value === '10 mail.example.test.' });
  const wrong = request(`dns://${__ENV.DNS}/x.test?type=NOPE`);
  check(wrong, { 'no such type': (r) => /NOPE/.test(r.error) && r.status === -1 });
  const none = request(`dns://${__ENV.DNS}/none.test`);
  check(none, { 'no such name': (r) => r.status === 3 && r.statusText === 'NXDOMAIN' });
  // Its answer does not fit into UDP.
  const big = request(`dns://${__ENV.DNS}/big.test`);
  check(big, { 'long answers': (r) => r.json().length === 200 });
  const silent = request(`dns://${__ENV.DNS}/silent.test`, { timeout: 300 });
  check(silent, { 'no answer': (r) => /time/.test(r.error) && r.status === -1 && r.duration < 3000 });

  const ping = request('ping://127.0.0.1', { timeout: '5s' });
  check(ping, { 'ping answers': (r) => r.error === null && r.duration > 0 });

  check(null, {
    'a missing plugin': () => /loadr plugin install kafka/.test(thrown(() => request('kafka://x/y'))),
    'own modules': () => /loadr\/grpc/.test(thrown(() => request('grpc://x/y'))),
    'a wrong option': () => /"methd"/.test(thrown(() => request('tcp://x:1', { methd: 'GET' }))),
  });
}
