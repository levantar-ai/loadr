// Assertions. `FAIL` names one that has to fail.
import { check } from 'loadr';
import { expect } from 'loadr/expect';

export const options = { iterations: 1, thresholds: { checks: ['rate==1'] } };

const why = (assertion) => {
  try {
    assertion();
  } catch (error) {
    return `${error.name}: ${error.message}`;
  }
  return 'passed';
};

function values() {
  expect(1).toBe(1);
  expect(NaN).toBe(NaN);
  expect({ a: [1, { b: 2 }], gone: undefined }).toEqual({ a: [1, { b: 2 }] });
  expect({ gone: undefined }).not.toStrictEqual({});
  expect(new Map([['a', new Set([1])]])).toEqual(new Map([['a', new Set([1])]]));
  expect(new Date(5)).toEqual(new Date(5));
  expect(new Date(5)).not.toEqual(new Date(6));
  expect(new Uint8Array([1, 2])).toEqual(new Uint8Array([1, 2]));
  expect(new Uint8Array([1, 2])).not.toEqual(new Uint8Array([1, 3]));
  expect([1, 2]).not.toEqual([1, 2, 3]);
  expect([1]).not.toEqual({ 0: 1 });
  expect(null).not.toEqual({});
  const [loop, other] = [{ n: 1 }, { n: 1 }];
  loop.self = loop;
  other.self = other;
  expect(loop).toEqual(other);

  expect('x').toBeTruthy();
  expect('').toBeFalsy();
  expect(null).toBeNull();
  expect(undefined).toBeUndefined();
  expect(0).toBeDefined();
  expect(NaN).toBeNaN();
  expect(2).toBeGreaterThan(1);
  expect(2).toBeGreaterThanOrEqual(2);
  expect(1).toBeLessThan(2);
  expect(2n).toBeLessThanOrEqual(2n);
  expect(0.1 + 0.2).toBeCloseTo(0.3);
  expect(0.31).not.toBeCloseTo(0.3);
  expect([1, 2]).toContain(2);
  expect('hello').toContain('ell');
  expect(new Set(['a'])).toContain('a');
  expect([{ a: 1 }]).toContainEqual({ a: 1 });
  expect('abc').toHaveLength(3);
  expect({ a: { b: [5] } }).toHaveProperty('a.b[0]', 5);
  expect({ 'a.b': 1 }).toHaveProperty(['a.b']);
  expect({}).not.toHaveProperty('toString');
  expect('order 12').toMatch(/\d+/);
  expect('order 12').toMatch('order');
  expect({ id: 1, user: { name: 'ada', age: 36 } }).toMatchObject({ user: { name: 'ada' } });
  expect({ id: 1 }).not.toMatchObject({ id: 2 });
  expect(new TypeError('x')).toBeInstanceOf(Error);
  const throws = () => {
    throw new RangeError('too far');
  };
  expect(throws).toThrow();
  expect(throws).toThrow('far');
  expect(throws).toThrow(/^too/);
  expect(throws).toThrow(RangeError);
  expect(throws).not.toThrow(TypeError);
  expect(() => 1).not.toThrow();
  expect({ id: 7, name: 'ada', tags: ['a', 'b'], at: 'x' }).toEqual({
    id: expect.any(Number),
    name: expect.stringMatching(/^a/),
    tags: expect.arrayContaining(['b']),
    at: expect.anything(),
  });
  expect({ a: 1, b: 'text' }).toEqual(expect.objectContaining({ b: expect.stringContaining('ex') }));
}

const PAGE = `data:text/html,<title>Shop</title><button id="go" disabled>Go</button>
  <input id="name" value="ada"><p id="note" class="big">  Two
  words </p><ul><li>a</li><li>b</li></ul><div id="late"></div>
  <script>setTimeout(() => { go.disabled = false; late.textContent = 'here'; }, 400)</script>`;

async function pages() {
  const { browser } = await import('loadr/browser');
  const page = await browser.newPage();
  try {
    await page.goto(PAGE);
    await expect(page).toHaveTitle('Shop');
    await expect(page).toHaveURL(/^data:/);
    await expect(page.locator('#late')).toHaveText('here');
    await expect(page.locator('#go')).toBeEnabled();
    await expect(page.locator('#go')).toBeVisible();
    await expect(page.locator('#gone')).toBeHidden();
    await expect(page.locator('#gone')).not.toBeVisible();
    await expect(page.locator('#note')).toHaveText('Two words');
    await expect(page.locator('#note')).toContainText('words');
    await expect(page.locator('#note')).toHaveAttribute('class', 'big');
    await expect(page.locator('#note')).not.toHaveAttribute('id', 'x');
    await expect(page.locator('#name')).toHaveValue('ada');
    await expect(page.locator('#name')).toBeEditable();
    await expect(page.locator('li')).toHaveCount(2);
    const quick = expect.configure({ timeout: 200 });
    const started = Date.now();
    let error;
    await quick(page.locator('#note')).toHaveText('Other').catch((e) => (error = e));
    check(null, {
      'a wrong text': () => /toHaveText\("Other"\).*received "Two words"/s.test(error.message),
      'waits only as long as told': () => Date.now() - started < 3000,
    });
  } finally {
    await page.close();
  }
}

export default async function () {
  if (__ENV.BROWSER) return pages();
  if (__ENV.FAIL === 'hard') {
    expect(404, 'the page exists').toBe(200);
    console.log('not reached');
  }
  if (__ENV.FAIL === 'soft') {
    expect.soft(404).toBe(200);
    console.log('went on');
    return;
  }
  values();
  expect(200, 'with a name').toBe(200);
  check(null, {
    'says what differs': () =>
      why(() => expect.soft === undefined || expect({ a: { b: 1 } }).toEqual({ a: { b: 2 } })) ===
      'ExpectationError: expect({ a: { b: 1 } }).toEqual({ a: { b: 2 } })\nat a.b: received 1, expected 2',
    'says what it is not': () =>
      why(() => expect('a').not.toBe('a')) === 'ExpectationError: expect("a").not.toBe("a")',
    'long values are cut': () => why(() => expect('x'.repeat(9999)).toBe('')).length < 400,
    'no such page': () => /a page or a locator/.test(why(() => expect(5).toBeVisible())),
  });
}
