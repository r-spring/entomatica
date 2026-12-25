// Entomatica board page: pieces of the Settings page that show what the editor says as it changes.
// New to this project. This file is GPLv3, as the rest of the page.

// While the page is open, each row that follows the editor paints itself again on every redraw.
let settingsLive = [];
const syncSettings = () => { if (eaDialog.open) for (const sync of settingsLive) sync(); };

// Each agent's own panel: whether tasks can open in it. A switch changes one setting of that agent's
// own extension. The editor names the setting and asks first, so a switch shows how things stand and
// never the click: it moves once the editor says it did.
const PANEL_SWITCHES = [
  { id: "claude", name: "Claude’s panel", agent: "Claude", extension: "Claude Code", relay: "entomatica-claude", how: () => state.claudePanel, reach: "in this VS Code profile" },
  { id: "codex", name: "Codex’s panel", agent: "Codex", extension: "Codex", relay: "entomatica-codex", how: () => state.codexPanel, reach: "in every VS Code profile on this PC" },
  { id: "grok", name: "Grok’s panel", agent: "Grok", extension: "Grok", relay: "entomatica-grok", how: () => (commandAtLeast("0.22.0") ? state.grokPanel : ""), reach: "in every VS Code profile on this PC" },
];
function panelControls() {
  const rows = PANEL_SWITCHES.map((panel) => {
    const box = el("input", { type: "checkbox", data: { focusKey: `panel:${panel.id}` } });
    box.onchange = () => { const on = box.checked; box.checked = !on; send(panel.id + (on ? "Connect" : "Disconnect")); };
    const note = el("span", { className: "muted", role: "status" });
    const restart = button("Restart extensions…", () => send("restartExtensions"), "Restart every extension in this window. The editor says what that does and asks first. Terminals keep running.", "b-sec");
    const again = button("Connect again…", () => send(panel.id + "Connect"), "Point the setting at the program where it is now. The editor asks first.", "b-sec");
    const row = el("div", { className: "set-panel" },
      el("label", { title: `Let tasks open in ${panel.name} ${panel.reach}. The editor names the one setting it changes, and asks first.` }, box, ` ${panel.name}`), note, restart, again);
    const sync = () => {
      const how = panel.how();
      row.hidden = !how;
      box.checked = how === "connected" || how === "restart" || how === "broken";
      box.disabled = how === "missing";
      restart.hidden = how !== "restart"; again.hidden = how !== "broken";
      setText(note, how === "missing" ? `The ${panel.extension} extension is not installed in this VS Code profile.`
        : how === "restart" ? `Connected, but ${panel.agent} in this window has not started through ${panel.relay} yet.`
        : how === "broken" ? `${panel.relay} is not where the setting says, so nothing opens in this panel.`
        : how === "connected" ? `Tasks can open in it, ${panel.reach}.` : "Tasks cannot open in it.");
    };
    sync(); settingsLive.push(sync);
    return row;
  });
  return [el("h3", { textContent: "Agents’ own panels" }), ...rows];
}
