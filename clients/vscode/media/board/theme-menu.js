// GPL-3.0-only. Preview only affects the current webview's rendering.
function openThemes() {
  const layouts = partChoices(PARTS.get("layout.board"));
  const palettes = BoardTheme.choices(state.look);
  const dialog = el("dialog", { cls: "vs theme-menu", ariaLabel: "Themes" });
  const picks = { layout: currentLook(), palette: eaPalette.dataset.palette };
  const original = { ...picks };
  const dismiss = (apply = false) => {
    const patch = {};
    if (apply && picks.layout !== original.layout) {
      if (inTab && tabLook()) patch.parts = { ...state.look?.parts, "layout.tab": picks.layout };
      else patch.layout = picks.layout;
    }
    if (apply && picks.palette !== original.palette) patch.palette = picks.palette;
    const restore = !!boardPreview;
    boardPreview = null;
    dialog.close();
    dialog.remove();
    if (Object.keys(patch).length) saveLook(patch);
    else if (restore) render();
    eaPalette.focus();
  };
  dialog.oncancel = (e) => { e.preventDefault(); dismiss(); };
  dialog.onclick = (e) => {
    const r = dialog.getBoundingClientRect();
    if (e.target === dialog && (e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom)) dismiss();
  };
  const cancel = button("Cancel", () => dismiss(), "Keep the current theme", "b-ghost");
  const row = (...children) => el("div", { cls: "row" }, children);
  const fill = () => el("span", { cls: "sp" });
  function preview() {
    const paint = () => { boardPreview = { ...picks }; render(); };
    const cycle = (key, label, items) => {
      const name = el("strong", { attr: { "aria-live": "polite" } });
      let index = items.findIndex(([id]) => id === picks[key]);
      const step = (delta) => {
        index = (index + items.length + delta) % items.length;
        [picks[key], name.textContent] = items[index];
        if (delta) paint();
      };
      step(0);
      const move = (delta, word) => {
        const b = button(delta < 0 ? "‹" : "›", () => step(delta), word + " " + label, "b-sec");
        b.setAttribute("aria-label", b.title);
        return b;
      };
      return row(move(-1, "Previous"), name, move(1, "Next"));
    };
    dialog.classList.add("preview-dock");
    dialog.replaceChildren(row(el("strong", { text: "Preview" }), fill(), cancel,
      button("Apply", () => dismiss(true), "Save this interface and palette", "b-pri")),
      cycle("layout", "interface", layouts), cycle("palette", "palette", palettes));
    paint();
    cancel.focus();
  }
  function grid(key, items) {
    return el("div", { cls: "theme-grid" }, items.map(([id, name]) => {
      const b = button(name, () => { picks[key] = id; dismiss(true); }, name, "b-sec");
      b.dataset[key] = id;
      b.setAttribute("aria-pressed", String(id === picks[key]));
      if (key === "palette") {
        const { vars } = BoardTheme.resolve({ ...state.look, palette: id }, BoardTheme.kind(), {});
        const swatch = el("span", { cls: "theme-swatch" });
        for (const token of ["background", "accent", "needs-input"]) {
          const stripe = el("i");
          stripe.style.backgroundColor = vars["--theme-w-" + token] || "var(--" + ({ background: "side", accent: "focus", "needs-input": "needs" })[token] + ")";
          swatch.append(stripe);
        }
        b.prepend(swatch);
      }
      return b;
    }));
  }
  dialog.append(row(el("h3", { text: "Themes" }), fill(), cancel, button("Preview", preview, "Try combinations on this board", "b-pri")),
    el("h4", { text: "Interface" }), grid("layout", layouts),
    el("h4", { text: isHighContrast() ? "Palette · High contrast keeps editor colours" : "Palette" }), grid("palette", palettes),
    row(button("Theme editor…", () => { dismiss(); send("themeEditor"); }, "Drag, resize, restyle and hide the parts of the board, on a sample of it in a tab of its own", "b-sec"),
      button("Edit theme…", () => { dismiss(); BoardTheme.openEditor(); }, "Change this theme’s colors, fonts and sizes from a list", "b-sec")));
  document.body.append(dialog);
  dialog.showModal();
  dialog.querySelector('[aria-pressed="true"]')?.focus();
}
