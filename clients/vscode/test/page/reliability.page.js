'use strict';
const assert = require('node:assert/strict');
const { pageTest } = require('./browser');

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
