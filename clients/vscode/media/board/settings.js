// Entomatica board page: Settings pieces that reflect live editor state (GPL-3.0-only).
let settingsLive = [];
const syncSettings = () => { if (eaDialog.open) for (const sync of settingsLive) sync(); };
const PANEL_SWITCHES = [
  { id: "claude", name: "Claude’s panel", agent: "Claude", extension: "Claude Code", relay: "entomatica-claude", how: () => state.claudePanel, reach: "in this VS Code profile" },
  { id: "codex", name: "Codex’s panel", agent: "Codex", extension: "Codex", relay: "entomatica-codex", how: () => state.codexPanel, reach: "in every VS Code profile on this PC" },
  { id: "grok", name: "Grok’s panel", agent: "Grok", extension: "Grok", relay: "entomatica-grok", how: () => (commandAtLeast("0.22.0") ? state.grokPanel : ""), reach: "in every VS Code profile on this PC" },
];
const PANEL_NOTES = {
  missing: (p) => `The ${p.extension} extension is not installed in this VS Code profile.`,
  restart: (p) => `Connected, but ${p.agent} in this window has not started through ${p.relay} yet.`,
  broken: (p) => `${p.relay} is not where the setting says, so nothing opens in this panel.`,
  connected: (p) => `Tasks can open in it, ${p.reach}.`,
};
function panelControls() {
  return [el("h3", { text: "Agents’ own panels" }), ...PANEL_SWITCHES.map((p) => {
    const box = el("input", { type: "checkbox", data: { focusKey: `panel:${p.id}` }, on: { change: () => { const on = box.checked; box.checked = !on; send(p.id + (on ? "Connect" : "Disconnect")); } } });
    const note = el("span", { cls: "muted", role: "status" });
    const restart = button("Restart extensions…", () => send("restartExtensions"), "Restart every extension in this window. The editor says what that does and asks first. Terminals keep running.", "b-sec");
    const again = button("Connect again…", () => send(p.id + "Connect"), "Point the setting at the program where it is now. The editor asks first.", "b-sec");
    const row = el("div", { cls: "set-panel" }, el("label", { title: `Let tasks open in ${p.name} ${p.reach}. The editor names the one setting it changes, and asks first.` }, box, ` ${p.name}`), note, restart, again);
    const sync = () => {
      const how = p.how();
      row.hidden = !how; box.checked = how === "connected" || how === "restart" || how === "broken"; box.disabled = how === "missing";
      restart.hidden = how !== "restart"; again.hidden = how !== "broken";
      setText(note, PANEL_NOTES[how] ? PANEL_NOTES[how](p) : "Tasks cannot open in it.");
    };
    sync(); settingsLive.push(sync); return row;
  })];
}
