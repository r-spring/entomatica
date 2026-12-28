// The files of the board page, in the order they load. Paths are relative to the media folder.
// The editor builds the page from this list, and so does the browser harness in test/.
(function (root) {
  const files = {
    styles: [
      'board/base.css', 'board/ui.css', 'board/shell.css', 'board/card.css', 'board/form.css',
      'board/looks/lanes.css', 'board/looks/inbox.css', 'board/looks/focus.css', 'board/looks/table.css', 'board/looks/control.css', 'board/looks/roles.css',
      'board/entomatica.css', 'board/workspaces/kit.css', 'board/workspaces/orbit.css', 'board/workspaces/time.css', 'board/workspaces/tracks.css',
      'board/workspaces/rundown.css', 'board/workspaces/rails.css', 'board/workspaces/timesheet.css',
      'board/workspaces/edition.css', 'board/workspaces/deck.css', 'board/appearance.css', 'board/extra.css', 'board/design.css', 'board/accounts.css', 'board/pr.css', 'board/notifications.css',
      'board/chat.css', 'board/goal-badge.css', 'board/profile-editor.css', 'board/plan-setup.css', 'board/speech-setup.css', 'board/card-badges.css', 'board/agents.css', 'board/horizon.css',
    ],
    // Eager subset for fast first paint; the remaining 44 assets live in `lazy` and load on demand.
    coreStyles: [
      'board/base.css', 'board/ui.css', 'board/shell.css', 'board/card.css', 'board/form.css',
      'board/looks/control.css', 'board/entomatica.css', 'board/appearance.css', 'board/extra.css',
      'board/accounts.css', 'board/notifications.css', 'board/chat.css', 'board/goal-badge.css',
      'board/card-badges.css', 'board/agents.css',
    ],
    // Classic scripts that share one set of names. Each may use what an earlier one defines when
    // it loads, and anything at all once the page is drawing. card-terminal.js loads the vendored
    // xterm files itself, the first time an open card shows a terminal.
    scripts: [
      'card-terminal.js', 'board/core.js', 'board/parts.js', 'board/order.js', 'board/form-start.js', 'board/hold-select.js', 'board/tooltip.js', 'board/ui.js', 'board/agent-settings.js', 'board/accounts.js', 'board/shell.js', 'board/notifications.js', 'board/drafts.js', 'board/alike.js', 'board/goal-badge.js', 'board/card-badges.js', 'board/card.js', 'board/agents.js', 'board/pr.js', 'board/refine.js', 'board/horizon.js', 'board/arrange.js', 'board/design.js', 'board/theme.js',
      'board/chat.js', 'board/profile-editor.js', 'board/plan-setup.js', 'board/speech-setup.js',
      'board/looks/lanes.js', 'board/looks/inbox.js', 'board/looks/focus.js', 'board/looks/table.js', 'board/looks/control.js', 'board/looks/roles.js',
      'board/workspaces/customize.js', 'board/workspaces/kit.js', 'board/workspaces/orbit.js', 'board/workspaces/time.js', 'board/workspaces/tracks.js',
      'board/workspaces/rundown.js', 'board/workspaces/rails.js', 'board/workspaces/timesheet.js',
      'board/workspaces/edition.js', 'board/workspaces/deck.js', 'board/settings.js', 'board/theme-menu.js', 'board/bar.js', 'board/click-away.js', 'board.js',
    ],
    coreScripts: [
      'card-terminal.js', 'board/core.js', 'board/parts.js', 'board/order.js', 'board/form-start.js',
      'board/hold-select.js', 'board/tooltip.js', 'board/ui.js', 'board/agent-settings.js', 'board/accounts.js',
      'board/shell.js', 'board/notifications.js', 'board/drafts.js', 'board/alike.js', 'board/goal-badge.js',
      'board/card-badges.js', 'board/card.js', 'board/agents.js', 'board/arrange.js', 'board/theme.js',
      'board/chat.js', 'board/looks/control.js', 'board/bar.js', 'board/click-away.js', 'board.js',
    ],
    lazy: {
      'look-lanes': { styles: ['board/looks/lanes.css'], scripts: ['board/looks/lanes.js'] },
      'look-inbox': { styles: ['board/looks/inbox.css'], scripts: ['board/looks/inbox.js'] },
      'look-focus': { styles: ['board/looks/focus.css'], scripts: ['board/looks/focus.js'] },
      'look-table': { styles: ['board/looks/table.css'], scripts: ['board/looks/table.js'] },
      'look-roles': { styles: ['board/looks/roles.css'], scripts: ['board/looks/roles.js'] },
      'ws-kit': { styles: ['board/workspaces/kit.css'], scripts: ['board/workspaces/customize.js', 'board/workspaces/kit.js'] },
      'ws-time': { styles: ['board/workspaces/time.css'], scripts: ['board/workspaces/time.js'] },
      'ws-orbit': { styles: ['board/workspaces/orbit.css'], scripts: ['board/workspaces/orbit.js'] },
      'ws-tracks': { styles: ['board/workspaces/tracks.css'], scripts: ['board/workspaces/tracks.js'] },
      'ws-rundown': { styles: ['board/workspaces/rundown.css'], scripts: ['board/workspaces/rundown.js'] },
      'ws-rails': { styles: ['board/workspaces/rails.css'], scripts: ['board/workspaces/rails.js'] },
      'ws-timesheet': { styles: ['board/workspaces/timesheet.css'], scripts: ['board/workspaces/timesheet.js'] },
      'ws-edition': { styles: ['board/workspaces/edition.css'], scripts: ['board/workspaces/edition.js'] },
      'ws-deck': { styles: ['board/workspaces/deck.css'], scripts: ['board/workspaces/deck.js'] },
      design: { styles: ['board/design.css'], scripts: ['board/design.js'] },
      'plan-setup': { styles: ['board/plan-setup.css'], scripts: ['board/plan-setup.js'] },
      pr: { styles: ['board/pr.css'], scripts: ['board/pr.js'] },
      'profile-editor': { styles: ['board/profile-editor.css'], scripts: ['board/profile-editor.js'] },
      'speech-setup': { styles: ['board/speech-setup.css'], scripts: ['board/speech-setup.js'] },
      horizon: { styles: ['board/horizon.css'], scripts: ['board/horizon.js'] },
      settings: { styles: [], scripts: ['board/settings.js'] },
      'theme-menu': { styles: [], scripts: ['board/theme-menu.js'] },
      refine: { styles: [], scripts: ['board/refine.js'] },
    },
  };
  if (typeof module === 'object' && module.exports) module.exports = files;
  else root.BOARD_FILES = files;
})(typeof globalThis !== 'undefined' ? globalThis : this);
