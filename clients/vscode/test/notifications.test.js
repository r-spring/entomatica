'use strict';
// The bell's list as the extension keeps it (media/board/notifications.js): what repeats, and what is unread.
const assert = require('node:assert/strict');
const { test } = require('node:test');
const { NotificationRingBuffer, attentionGroups } = require('../media/board/notifications.js');

test('attention gives older questions priority and separates changes from existing work', () => {
  const asked = { status: 'needs-input', attention: 'asked', state: 'running' };
  const groups = attentionGroups([
    { ...asked, id: '1', statusAt: 20, updatedAt: 20 }, { ...asked, id: '2', statusAt: 10, updatedAt: 10 },
    { id: '3', status: 'running', updatedAt: 21 }, { id: '4', status: 'running', updatedAt: 12 },
    { id: '5', status: 'review', checks: 'failed', updatedAt: 10 },
  ], 15);
  assert.deepEqual(groups.get('Waiting for you').map(t => [t.id, t.changed]), [['2', false], ['1', true]]);
  assert.deepEqual(groups.get('Other changes').map(t => t.id), ['3']);
  assert.deepEqual(groups.get('Problems').map(t => t.id), ['5']);
  assert.deepEqual(groups.get('Ready for review'), []);
});

const asks = { kind: 'needs-you', title: '#3 Choose the column type asked you something.', cardId: '3' };

test('a task that asks again after its notice was read is unread again', () => {
  let now = Date.parse('2026-12-25T10:00:00Z');
  const bell = new NotificationRingBuffer({ now: () => new Date(now) });
  bell.push(asks);
  bell.markAllRead();
  now += 20 * 60000;
  bell.push(asks);
  assert.equal(bell.unreadCount(), 1, 'the badge says that something is new');
  assert.deepEqual(bell.list().map((n) => n.at), ['2026-12-25T10:20:00.000Z', '2026-12-25T10:00:00.000Z']);
});

test('the same notice twice before it is read is one line, at its latest time', () => {
  let now = Date.parse('2026-12-25T10:00:00Z');
  const bell = new NotificationRingBuffer({ now: () => new Date(now) });
  bell.push(asks);
  now += 60000;
  bell.push(asks);
  assert.equal(bell.unreadCount(), 1);
  assert.deepEqual(bell.list().map((n) => n.at), ['2026-12-25T10:01:00.000Z']);
});
