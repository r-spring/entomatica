// What the theme editor asks of the board it draws (canvas.js). It is the last script of the board's page, so it reaches
// what the others share, and the editor around the frame reaches it as the frame's `ThemeCanvas`.
window.ThemeCanvas = {
  BoardTheme, BoardDesign, PART_LIST,
  // Draws the board as `look` has it, with a card or the New task form open, or neither.
  draw(look, { view = "board", done = false } = {}) {
    state = { ...state, look };
    lookArrived = true;
    const open = view === "card" ? "3" : null, compose = view === "form";
    if (boardUi.sel !== open || boardUi.compose !== compose || boardUi.doneOpen !== done) Object.assign(boardUi, { sel: open, compose, doneOpen: done, filter: "all", tab: "", query: "", folded: [], accounts: false });
    render();
  },
  // The classes of VS Code's kind of theme (dark, light, high contrast), as the page around has them.
  kind(names) {
    const now = [...document.body.classList].filter((c) => c.startsWith("vscode-"));
    if (now.join(" ") === names.join(" ")) return;
    document.body.classList.remove(...now); document.body.classList.add(...names);
    render();
  },
  ready: () => snapshotReady && !!mounted,
  layouts: () => partChoices(PARTS.get("layout.board")),
  colors: (names) => BoardTheme.drawnColors(names),
};
