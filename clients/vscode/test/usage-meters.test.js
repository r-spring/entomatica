'use strict';
// Which usage meters the board shows (media/board/accounts.js), run with stand-ins for the page.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

const now = Date.now(), ahead = Math.floor(now / 1000) + 86400;
const win = (minutes, used, of) => ({ minutes, used, resets: ahead, ...(of ? { of } : {}) });
const signIn = (provider, windows) => ({ provider, dir: '', accounts: [], default: true, signed_in: true, email: 'you@example.com', at: Math.floor(now / 1000), asked: 1, windows });

function page(usage) {
  const node = () => ({ dataset: {}, append() {}, replaceChildren() {}, setAttribute() {}, addEventListener() {}, classList: { toggle() {} } });
  const context = vm.createContext({
    el: node, button: node, iconButton: node, icon: node, withToggle: node, setInterval() {}, document: {},
    clock: () => 'later', formatHostDate: () => 'later', commandTime: () => 'later', shortAge: () => 'now',
    AGENT_PROVIDERS: [['claude', 'Claude'], ['antigravity', 'Antigravity']], PROVIDER_NAMES: { claude: 'Claude', antigravity: 'Antigravity' },
    state: { usage, limits: [], accounts: [], look: {} },
    asPart: (_id, of) => of, partOn: () => true, partValue: () => undefined, partsSig: () => '',
  });
  context.saveLook = (patch) => { context.state.look = { ...context.state.look, ...patch }; };
  vm.runInContext(fs.readFileSync(path.join(__dirname, '..', 'media', 'board', 'accounts.js'), 'utf8'), context);
  context.bars = (provider) => Array.from(context.stripEntry(provider, now).bars, (b) => b.pct);
  return context;
}

test('Antigravity shows its Gemini meters, and the other models only once turned on', () => {
  const other = win(10080, 100, 'Claude and GPT models');
  const p = page([signIn('antigravity', [win(300, 40, 'Gemini Models'), win(10080, 10, 'Gemini Models'), win(300, 0, 'Claude and GPT models'), other])]);
  assert.deepEqual(p.bars('antigravity'), [40, 10]);
  assert.equal(p.stripEntry('antigravity', now).capped, false);
  assert.match(p.signInHeadroom('antigravity', '', now).text, /60% left.*Claude and GPT models at 100%/);
  p.setMeter('antigravity', other, true);
  assert.deepEqual(p.bars('antigravity'), [40, 10, 100]);
  p.setMeter('antigravity', other, false);
  assert.equal(p.state.look.meters, undefined, 'the default is not kept');
});

test('any meter of any provider can be turned off, and a limit still counts', () => {
  const week = win(10080, 100);
  const p = page([signIn('claude', [win(300, 20), week, win(10080, 60, 'Fable')])]);
  assert.deepEqual(p.bars('claude'), [20, 100]);
  p.setMeter('claude', week, false);
  assert.deepEqual(p.bars('claude'), [20]);
  assert.equal(p.stripEntry('claude', now).capped, true);
});
