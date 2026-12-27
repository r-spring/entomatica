// Entomatica board page: Dictate's setup screen (speech-setup.js). New to this project, GPLv3.
// Downloads and runs nothing: every button sends a `speechSetup` message to the editor.
const BoardSpeechSetup = (() => {
  let view = {}, picked = "", drawn = "", first = false, why = "", all = false;
  const ask = (what, more = {}) => send("speechSetup", { do: what, ...more });
  const size = (b) => (b >= 1e9 ? `${(b / 1e9).toFixed(1)} GB` : `${Math.max(1, Math.round(b / 1e6))} MB`);
  const p = (text, cls = "") => el("p", { text, cls }), sec = (ms) => `${(ms / 1000).toFixed(1)} seconds`;
  let body, box, dlg, tryBox, folderBox, own, bar, barText;
  function ensureDialog() {
    if (dlg) return dlg;
    body = el("div", { cls: "ss-body" });
    box = dialogBox("speech-setup", "Set up dictation", [body], { onClose: () => { dropDictation("setup"); if (first) { first = false; ask("no"); } } });
    box.titleEl.tabIndex = -1; box.titleEl.autofocus = true;
    dlg = box.dlg; tryBox = el("textarea", { rows: 3, ariaLabel: "Try dictation here", placeholder: "Press Dictate and say a sentence." });
    folderBox = el("input", { type: "text", ariaLabel: "Folder", spellcheck: false, on: { change: () => ask("folder", { folder: folderBox.value }) } });
    own = Object.fromEntries([["model", "Model file", "Optional: C:\\models\\my-model.bin"], ["program", "Program", "Not needed for a Whisper or Parakeet model"], ["args", "Arguments", "None"]]
      .map(([k, ariaLabel, placeholder]) => [k, el("input", { type: "text", ariaLabel, placeholder, spellcheck: false, data: { own: k } })]));
    bar = el("progress", { max: 1, ariaLabel: "Download" }); barText = p("", "muted");
    return dlg;
  }
  const ownNow = () => ({ model: own.model.value, program: own.program.value, args: own.args.value });
  const withBrowse = (inp, what) => el("div", { cls: "ss-pick" }, inp, button("Browse\u2026", () => ask("browse", { what, own: ownNow() }), "", "b-sec"));
  const choice = (value, name, about, side, badge) => el("label", { cls: "ss-choice" },
    el("input", { type: "radio", name: "speech-setup", value, checked: picked === value, onchange: () => { picked = value; draw(true); } }),
    el("span", { cls: "ss-what" }, el("span", {}, el("strong", { text: name }), badge ? el("span", { cls: "ss-badge", text: badge }) : null), el("span", { cls: "muted", text: about })),
    el("span", { cls: "ss-size muted", text: side }));

  function drawChoose() {
    if (!view.ready) return [p("Looking at this computer\u2026", "muted")];
    const setups = view.setups || [];
    if (picked !== "own" && !setups.some((s) => s.id === picked)) picked = setups[0]?.id || "own";
    const now = setups.find((s) => s.id === picked), best = setups.find((s) => s.recommended);
    const every = all || !best || picked !== best.id, shown = every ? setups : [best];
    const go = picked === "own" ? button("Check and use it", () => ask("own", { ...ownNow(), folder: folderBox.value }), "", "b-pri")
      : button(now?.download ? "Download and install" : "Use it", () => ask("install", { setup: picked, folder: now?.download ? folderBox.value : view.folder }), "", "b-pri");
    return [
      why ? p(why, "ss-error") : null, view.error ? el("p", { cls: "ss-error", text: view.error, attr: { role: "alert" } }) : null,
      p("Talk instead of typing. It runs on this computer, and Entomatica never sends your voice anywhere."),
      view.now ? p(`Dictate is set up now with ${view.now}. Choosing again replaces that.`, "muted") : null,
      el("div", { cls: "ss-choices", attr: { role: "radiogroup", "aria-label": "Speech program" } },
        shown.map((s) => choice(s.id, s.name, s.about, s.download ? `${size(s.download)} download` : "Already downloaded", s.recommended ? "Recommended" : "")),
        every ? choice("own", "My own model or program", "A model file you have, or any program that turns a recording into text.", "", "") : null),
      every ? null : button("Other choices, or my own model\u2026", () => { all = true; draw(true); body.querySelector("input[type=radio]:checked")?.focus(); }, "", "b-ghost"),
      p(`This computer: ${view.computer}.${best ? ` ${best.name.replace(",", "")} is recommended because ${best.why}.` : " There is no official download for it, so use a program of your own."}${view.note ? ` ${view.note}` : ""}`, "muted"),
      picked === "own" ? el("div", { cls: "form" }, field("Model file", withBrowse(own.model, "model")), field("Program", withBrowse(own.program, "program")), field("Arguments for the program", own.args),
        p("A Whisper or Parakeet model (ggml-*.bin) needs nothing else: the right program is downloaded for it. For another program, {audio} is the recording, a WAV file, {model} your model file, and {output} a name it may write the words to, with .txt added. Without {audio} it starts when you press Dictate and is given the recording on its input. It should print the words, or write them.", "muted")) : null,
      (now ? now.download : picked === "own" && setups.length) ? el("div", { cls: "form" }, field("Install in", withBrowse(folderBox, "folder")),
        p(`${now ? `Needs ${size(now.room)} while installing. ` : ""}${Number.isFinite(view.free) ? `${size(view.free)} is free there. ` : ""}Every profile and VS Code window of yours on this computer can use it.`, "muted")) : null,
      now?.files.length ? el("details", {}, el("summary", { text: "What is downloaded" }), el("ul", {}, now.files.map((f) => el("li", { text: `${f.name}: ${f.file} from ${f.from}, ${size(f.size)}` }))), p("These are the official files. Each is checked against its published fingerprint before it is used.", "muted")) : null,
      el("div", { cls: "row ss-acts" }, go, button(first ? "No, I don\u2019t want dictation" : "Not now", () => dlg.close(), first ? "Dictate stays beside the prompt box, and opens this whenever you want it." : "", "b-sec"),
        view.entomatical ? button("Copy my setup from Entomatical", () => ask("copy"), "Shows what it found there before anything is saved.", "b-ghost") : null),
    ];
  }
  const stages = {
    installing: () => [p("Installing dictation"), bar, barText, p("You can close this. It goes on, and Dictate opens it again.", "muted"), el("div", { cls: "row ss-acts" }, button("Cancel", () => ask("cancel"), "Stops, and keeps only what was already whole.", "b-sec"))],
    checking: () => [p("Checking that it runs on this computer\u2026"), p("The first start is the slowest one.", "muted"), el("div", { cls: "row ss-acts" }, button("Cancel", () => ask("cancel"), "", "b-sec"))],
    done: () => {
      const timed = Number.isFinite(view.writing), slow = timed && view.writing > 5000, loading = timed ? view.took - view.writing : view.took;
      return [
        slow ? p(`${view.engine} runs, but slowly here: ten seconds of speech takes about ${sec(view.writing)} to write. A smaller choice, or trying again when the computer is less busy, will be quicker.`, "ss-error")
          : p(timed ? `${view.engine} works. Ten seconds of speech takes about ${sec(view.writing)} to write.` : `${view.engine} works. The check took ${sec(view.took)}.`),
        loading > 5000 ? p(`${timed ? `Its model takes ${sec(loading)} to load. That` : "Any loading"} happens while you speak, so only a sentence shorter than that waits for the rest of it.`, "muted") : null,
        field("Try it", tryBox), p("The same button is beside every prompt box. In a terminal, press F8.", "muted"),
        el("div", { cls: "row ss-acts" }, dictateButton("setup", "b-sec"), button("Done", () => dlg.close(), "", "b-pri"), button("Choose another", () => { dropDictation("setup"); ask("look"); }, "", "b-ghost")),
      ];
    },
  };
  function draw(force) {
    const { progress, ...rest } = view, now = JSON.stringify([rest, picked, first, why]);
    if (force || now !== drawn) {
      const focus = document.activeElement, keep = focus && body.contains(focus) ? focus : null, val = keep?.type === "radio" ? keep.value : "";
      body.replaceChildren(...(stages[view.stage] || drawChoose)().filter(Boolean));
      if (val) body.querySelector(`input[type=radio][value="${cssEsc(val)}"]`)?.focus(); else if (keep?.isConnected) keep.focus();
      drawn = now;
    }
    if (view.stage === "installing") {
      const pr = view.progress || {};
      if (pr.total) { bar.max = pr.total; bar.value = pr.got; } else bar.removeAttribute("value");
      setText(barText, pr.total ? `${pr.what}: ${size(pr.got)} of ${size(pr.total)}` : `${pr.what || "Starting"}\u2026`);
    }
  }
  function receive(m) {
    const { type, open, first: isFirst, why: reason, ...rest } = m, before = view;
    view = open || rest.stage !== undefined ? rest : { ...before, ...rest };
    if (open) { all = false; first = isFirst === true; why = typeof reason === "string" ? reason : ""; ensureDialog(); }
    if (!dlg) return;
    if (view.folder && view.folder !== before.folder) folderBox.value = view.folder;
    for (const k of Object.keys(own)) if (view.own && view.own[k] !== before.own?.[k]) own[k].value = view.own[k];
    if (view.stage !== "choose" || view.error) why = "";
    if (open) { box.open(); if (first) holdDialog(dlg); ask("look"); }
    if (dlg.open) draw();
  }
  return { receive, box: () => (dlg?.open && tryBox?.isConnected ? tryBox : null) };
})();
