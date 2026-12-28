# DNS & ping

Both are built in, for YAML tests and for scripts.

## DNS

`dns://server[:port]/name?type=TYPE` asks one DNS server for one name:

```yaml
scenarios:
  resolver:
    executor: constant-arrival-rate
    rate: 200
    duration: 1m
    pre_allocated_vus: 20
    flow:
      - request:
          url: dns://1.1.1.1/example.com?type=AAAA
          checks:
            - { type: status, equals: 0 }                    # NOERROR
            - { type: jsonpath, expression: "$[0].value", exists: true }
thresholds:
  dns_req_duration: ["p(95)<50"]
```

- `type` is `A` unless given: `AAAA`, `CNAME`, `MX`, `NS`, `TXT`, `SOA`, `SRV`, `PTR`, …
- The status is the server's response code: 0 `NOERROR`, 2 `SERVFAIL`, 3 `NXDOMAIN`,
  5 `REFUSED`. Everything but 0 counts as failed in `http_req_failed`. It is -1 if no
  answer came.
- The body is a JSON list of `{ name, type, ttl, value }`.
- Questions go over UDP. An answer that does not fit is fetched over TCP; `&tcp=1` uses
  TCP from the start.
- The server has to be named: the test measures that one, not this machine's cache.

## Ping

`ping://host` sends one ICMP echo request and waits for the reply:

```yaml
- request:
    url: ping://gateway.example.com
    timeout: 2s
```

`ping_req_duration` is the round trip. No reply within `timeout` is an error.

No administrator rights are needed. Some Linux systems and Kubernetes clusters forbid it
all the same; there, allow it with
`sudo sysctl net.ipv4.ping_group_range="0 2147483647"`.

## In scripts

```js
import { check } from 'loadr';
import { request } from 'loadr/request';

export default function () {
  const dns = request('dns://1.1.1.1/example.com');
  check(dns, { resolves: (r) => r.status === 0 && r.json().length > 0 });
  const ping = request('ping://example.com', { timeout: '2s' });
  check(ping, { answers: (r) => r.error === null });
}
```

[`request()`](../js/api.md#any-protocol-v8) works for every other protocol too.

## Metrics

`dns_reqs`, `dns_req_duration`, `ping_reqs` and `ping_req_duration`.
