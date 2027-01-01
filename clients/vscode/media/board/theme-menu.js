// GPL-3.0-only. Preview only affects the current webview's rendering.
function openThemes() {
  const layouts = partChoices(PARTS.get("layout.board"));
  const palettes = BoardTheme.choices(state.look);
  const picks = { layout: currentLook(), palette: eaPalette.dataset.palette };
  const original = { ...picks };
  let closed = false;
  const finish = (apply = false) => {
    if (closed) return;
    closed = true;
    const patch = {};
    if (apply && picks.layout !== original.layout) {
      if (inTab && tabLook()) patch.parts = { ...state.look?.parts, "layout.tab": picks.layout };
      else patch.layout = picks.layout;
    }
    if (apply && picks.palette !== original.palette) patch.palette = picks.palette;
    const restore = !!boardPreview;
    boardPreview = null;
    if (dialog.open) dialog.close();
    dialog.remove();
    if (Object.keys(patch).length) saveLook(patch);
    else if (restore) render();
    eaPalette.focus();
  };
  const body = el("div", { cls: "theme-menu-body" });
  const box = dialogBox("theme-menu", "Themes", [body], { live: true, onClose: () => finish(false) });
  const dialog = box.dlg;
  box.closeBtn.onclick = () => finish(false);
  dialog.oncancel = (e) => { e.preventDefault(); finish(false); };
  const cancel = button("Cancel", () => finish(false), "Keep the current theme", "b-ghost");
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
    box.header.hidden = true;
    dialog.classList.add("preview-dock");
    body.replaceChildren(row(el("strong", { text: "Preview" }), fill(), cancel,
      button("Apply", () => finish(true), "Save this interface and palette", "b-pri")),
      cycle("layout", "interface", layouts), cycle("palette", "palette", palettes));
    paint();
    cancel.focus();
  }
  function grid(key, items) {
    return el("div", { cls: "theme-grid" }, items.map(([id, name]) => {
      const b = button(name, () => { picks[key] = id; finish(true); }, name, "b-sec");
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
  box.header.append(cancel, button("Preview", preview, "Try combinations on this board", "b-pri"));
  box.header.insertBefore(cancel, box.closeBtn);
  box.header.insertBefore(box.header.lastElementChild, box.closeBtn);
  body.append(row(button("Theme editor…", () => { finish(false); send("themeEditor"); }, "Try a beginner theme or make your own on a sample board in a new tab", "b-sec"),
    el("span", { cls: "muted", text: "Try beginner themes on sample tasks." })),
    el("h4", { text: "Interface" }), grid("layout", layouts),
    el("h4", { text: isHighContrast() ? "Palette · High contrast keeps editor colours" : "Palette" }), grid("palette", palettes),
    button("Edit theme…", () => { finish(false); BoardTheme.openEditor(); }, "Change this theme’s colors, fonts and sizes from a list", "b-sec"));
  box.open();
  dialog.querySelector('[aria-pressed="true"]')?.focus();
}
