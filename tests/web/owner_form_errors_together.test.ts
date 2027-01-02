// N06: the owner form reports a bad password and a bad setup token together.
//
// When a token is typed, the form sends the request even with a short password:
// the server checks the token first and creates nothing with a bad password, so
// a 403 means both are wrong. With no token the form says so without a request.
// The server half is f4_m2b_register_rejects_wrong_setup_token in
// rust/apps/server/tests/all_182_server_routes.rs.
import { expect, test } from 'bun:test';
import { lift, read, scriptElements, t } from './lib/web.ts';

const SHORT = 'Password must be at least 10 characters';
const scripts = scriptElements(read('templates/onboarding.html'))
  .map(({ body }) => body).filter(code => code.includes('function handleRegister('));

async function submit(setup_token: string, status: number) {
  expect(scripts).toHaveLength(1);
  const make = (): any => ({
    textContent: '', innerHTML: '', disabled: false, value: '',
    classList: { add(c: string) { this.set.add(c); }, remove(c: string) { this.set.delete(c); }, set: new Set() },
    replaceChildren(...kids: any[]) { this.textContent = kids.map(kid => kid.textContent).join('\n'); },
  });
  const steps = [1, 2, 3, 4].map(make);
  const el: any = { 'reg-error': make(), 'submit-btn': make() };
  for (const [id, value] of Object.entries({ username: 'owner', password: 'ninechars', password_confirm: 'ninechars', setup_token })) {
    el[id] = { ...make(), value };
  }
  steps.forEach((step, i) => { el[`step-${i + 1}`] = step; });
  const requests: string[] = [];
  await lift(scripts[0].replace(/\{\{.*?\}\}/g, '"CashPilot setup token:"'), ['handleRegister'], {
    t, setTimeout() {},
    document: {
      getElementById: (id: string) => el[id] || null, createElement: make,
      querySelectorAll: (sel: string) => (sel === '.step' ? steps : []),
    },
    fetch: async (url: string) => { requests.push(url); return { type: 'basic', status, text: async () => '' }; },
  }).handleRegister({ preventDefault() {} });
  expect(steps.some(step => step.classList.set.has('active'))).toBe(false);
  expect(el['reg-error'].classList.set.has('visible')).toBe(true);
  return { requests, error: el['reg-error'].textContent };
}

test('a short password and a wrong token show both after one submit', async () => {
  const { requests, error } = await submit('wrong', 403);
  expect(requests).toEqual(['/register']);
  expect(error).toContain(SHORT);
  expect(error).toContain('That setup token was not accepted.');
});

test('a short password with a good token shows only the password', async () => {
  expect((await submit('right', 400)).error).toBe(SHORT);
});

test('a short password with no token says both without a request', async () => {
  const { requests, error } = await submit('', 403);
  expect(requests).toEqual([]);
  expect(error).toContain(SHORT);
  expect(error).toContain('The setup token is required.');
});

test('the script finder reads the tag in any case, as a browser does', () => {
  expect(scriptElements('<SCRIPT type="module">a()</SCRIPT ><scripts>no</scripts>\n<script>b()</script>')).toEqual([
    { tag: '<SCRIPT type="module">', body: 'a()' },
    { tag: '<script>', body: 'b()' },
  ]);
});
