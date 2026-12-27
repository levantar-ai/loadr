import http from 'loadr/http';
import { check } from 'loadr';
import exec from 'loadr/execution';

// Loading takes a while, which must not count as part of the test.
const started = Date.now();
while (Date.now() - started < 100);

const all = { duration: '2s', executor: 'constant-vus', vus: 3 };
export const options = {
  rps: 40,
  noCookiesReset: true,
  throw: true,
  minIterationDuration: '100ms',
  summaryTrendStats: ['p(99.9)', 'count'],
  scenarios: {
    batches: { ...all, exec: 'batches', env: { WHO: 'batches' } },
    singles: { ...all, exec: 'singles', env: { WHO: 'singles' } },
    once: { executor: 'per-vu-iterations', vus: 1, iterations: 3, exec: 'once' },
  },
  // Both scenarios together keep to the limit.
  thresholds: { checks: ['rate==1'], http_reqs: ['count>60', 'count<110'] },
};
const base = __ENV.BASE;

export function batches() {
  http.batch([`${base}/json`, `${base}/json`, `${base}/json`]);
  check(__ENV.WHO, { 'has its own environment': (who) => who === 'batches' });
}

export function singles() {
  http.get(`${base}/json`);
  check(__ENV.WHO, { 'has its own environment': (who) => who === 'singles' });
}

export function once() {
  const { instance, scenario, test } = exec;
  check(null, {
    'knows the options': () => test.options.rps === 40,
    'the clock starts when all are ready': () =>
      __ITER > 0 || instance.currentTestRunDuration < 400,
    'iterations take their least time': () =>
      Date.now() - scenario.startTime >= __ITER * 100,
    'knows its progress': () => scenario.progress === __ITER / 3,
    'counts users': () => instance.vusInitialized === 7 && instance.vusActive <= 7,
    'keeps its cookies': () =>
      __ITER === 0
        ? !!http.cookieJar().set(base, 'kept', '1') || true
        : http.cookieJar().cookiesForURL(base).kept[0] === '1',
    'errors are thrown': () => {
      try {
        http.get('http://127.0.0.1:1/');
      } catch (error) {
        return true;
      }
    },
    'files outside are allowed': () => open(`${__ENV.OUTSIDE}/note.txt`) === 'hello',
  });
}

export function handleSummary(data) {
  const { values } = data.metrics.http_req_duration;
  return { stdout: Object.keys(values).join() };
}
