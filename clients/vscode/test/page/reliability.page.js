'use strict';
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

pageTest('patches keep unchanged rows and request a snapshot on a gap', 'layout=table&command=0.36.1', async (page, { sent }) => {
  const result = await page.evaluate(() => {
    const post = body => window.dispatchEvent(new MessageEvent('message', { data: { type: 'board', ...body } }));
    const rows = state.tasks.map(t => t._raw);
    post({ board: { version: 1, tasks: rows }, revision: 10 });
    const saved = state.tasks[1];
    post({ base: 10, revision: 11, patch: [{ ...rows[0], title: 'changed' }] });
    post({ base: 12, revision: 13, patch: [rows[0]] });
    render();
    return [state.tasks[0].title, saved === state.tasks[1], snapshotRevision];
  });
  assert.deepEqual(result, ['changed', true, 11]);
  assert.equal((await sent('boardSnapshot')).length, 1);
});

pageTest('an account read error keeps the list and clears on repair', 'layout=control&command=0.36.1', async page => {
  const result = await page.evaluate(() => {
    const accounts = [{ name: 'work', provider: 'codex' }];
    const show = message => {
      window.dispatchEvent(new MessageEvent('message', { data: { type: 'accounts', ...message } }));
      render();
      return [state.accounts, noticeBox.hidden ? '' : noticeText.textContent];
    };
    show({ accounts });
    return [show({ accounts: null, error: 'Retrying automatically.' }), show({ accounts })];
  });
  const rows = [{ name: 'work', provider: 'codex' }];
  assert.deepEqual(result, [[rows, 'Retrying automatically.'], [rows, '']]);
});
