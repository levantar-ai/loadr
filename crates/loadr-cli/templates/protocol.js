import http from 'loadr/http';
import { check, group, sleep } from 'loadr';

const BASE = __ENV.BASE_URL || 'http://localhost:8080';

export const options = {
  scenarios: {
    // Users that come, stay and go.
    visitors: {
      executor: 'ramping-vus',
      exec: 'visit',
      stages: [
        { duration: '30s', target: 10 },
        { duration: '1m', target: 10 },
        { duration: '30s', target: 0 },
      ],
    },
    // A fixed number of requests per second, however slow the answers are.
    orders: {
      executor: 'constant-arrival-rate',
      exec: 'order',
      rate: 5,
      timeUnit: '1s',
      duration: '2m',
      preAllocatedVUs: 10,
    },
  },
  thresholds: {
    checks: ['rate>0.99'],
    'http_req_duration{scenario:visitors}': ['p(95)<500'],
    'http_req_duration{scenario:orders}': ['p(95)<800'],
  },
};

// Runs once before the test; what it returns goes to every function below.
export function setup() {
  return { started: new Date().toISOString() };
}

export function visit() {
  group('front page', () => {
    const res = http.get(`${BASE}/`);
    check(res, { 'front page is there': (r) => r.status === 200 });
  });
  sleep(Math.random() * 2 + 1);
}

export function order(data) {
  const body = JSON.stringify({ item: 1, since: data.started });
  const res = http.post(`${BASE}/orders`, body, {
    headers: { 'Content-Type': 'application/json' },
  });
  check(res, { 'order was taken': (r) => r.status >= 200 && r.status < 300 });
}

// Runs once at the end.
export function teardown(data) {
  console.log(`started at ${data.started}`);
}
