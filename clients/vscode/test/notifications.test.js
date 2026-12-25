'use strict';
// The bell's list as the extension keeps it (media/board/notifications.js): what repeats, and what is unread.
const assert = require('node:assert/strict');
const { test } = require('node:test');
const { NotificationRingBuffer } = require('../media/board/notifications.js');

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
