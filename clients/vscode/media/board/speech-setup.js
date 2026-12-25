// Entomatica board page: Dictate's setup, one screen in the panel. It shows what the editor says about
// this computer (speech-setup.js of the sidebar), a recommended choice, where it goes and what is
// downloaded, then the progress, the check, and a box to try it in. The page downloads and runs
// nothing: each button is a message to the editor. New to this project, GPLv3 as the rest.
const BoardSpeechSetup = (() => {
  let view = {}, picked = "", drawn = "", first = false, why = "", all = false; // all: every choice is shown
  const ask = (what, more = {}) => send("speechSetup", { do: what, ...more });
  const size = (bytes) => bytes >= 1e9 ? `${(bytes / 1e9).toFixed(1)} GB` : `${Math.max(1, Math.round(bytes / 1e6))} MB`;
  const p = (textContent, className = "") => el("p", { textContent, className });
  const seconds = (ms) => `${(ms / 1000).toFixed(1)} seconds`;

  const body = el("div", { className: "ss-body" });
  // Focus starts here, not on a button: the screen can open while someone types, and Enter downloads nothing.
  const title = el("h3", { textContent: "Set up dictation", tabIndex: -1, autofocus: true });
  const dlg = el("dialog", { className: "vs ea-dialog speech-setup", ariaLabel: "Set up dictation" },
    el("header", { className: "row" }, title, el("span", { className: "sp" }), iconButton("Close", "x", () => dlg.close())), body);
  const tryBox = el("textarea", { rows: 3, ariaLabel: "Try dictation here", placeholder: "Press Dictate and say a sentence." });
  // Closed without an answer counts as one: Dictate opens it again whenever it is wanted.
  dlg.addEventListener("close", () => { dropDictation("setup"); if (first) { first = false; ask("no"); } });

  const folderBox = el("input", { type: "text", ariaLabel: "Folder", spellcheck: false });
  folderBox.addEventListener("change", () => ask("folder", { folder: folderBox.value }));
  const ownBox = (key, label, placeholder) => el("input", { type: "text", ariaLabel: label, placeholder, spellcheck: false, data: { own: key } });
  const own = {
    model: ownBox("model", "Model file", "Optional: C:\\models\\my-model.bin"),
    program: ownBox("program", "Program", "Not needed for a Whisper or Parakeet model"),
    args: ownBox("args", "Arguments", "None"),
  };
  const ownNow = () => ({ model: own.model.value, program: own.program.value, args: own.args.value });
  const browse = (what) => button("Browse\u2026", () => ask("browse", { what, own: ownNow() }), "", "b-sec");
  const withBrowse = (box, what) => el("div", { className: "ss-pick" }, box, browse(what));

  function choice(value, name, about, side, badge) {
    const radio = el("input", { type: "radio", name: "speech-setup", value, checked: picked === value, onchange: () => { picked = value; draw(true); } });
    return el("label", { className: "ss-choice" }, radio,
      el("span", { className: "ss-what" }, el("span", {}, el("strong", { textContent: name }), badge ? el("span", { className: "ss-badge", textContent: badge }) : null), el("span", { className: "muted", textContent: about })),
      el("span", { className: "ss-size muted", textContent: side }));
  }

  function drawChoose() {
    if (!view.ready) return [p("Looking at this computer\u2026", "muted")];
    const setups = view.setups || [];
    if (picked !== "own" && !setups.some((s) => s.id === picked)) picked = setups.length ? setups[0].id : "own";
    const now = setups.find((s) => s.id === picked), best = setups.find((s) => s.recommended);
    // The recommended choice alone, until the others are asked for or one of them is picked.
    const every = all || !best || picked !== best.id, shown = every ? setups : [best];
    const parts = [
      why ? p(why, "ss-error") : null,
      view.error ? el("p", { className: "ss-error", textContent: view.error, attr: { role: "alert" } }) : null,
      p("Talk instead of typing. It runs on this computer, and Entomatica never sends your voice anywhere."),
      view.now ? p(`Dictate is set up now with ${view.now}. Choosing again replaces that.`, "muted") : null,
      el("div", { className: "ss-choices", attr: { role: "radiogroup", "aria-label": "Speech program" } },
        ...shown.map((s) => choice(s.id, s.name, s.about, s.download ? `${size(s.download)} download` : "Already downloaded", s.recommended ? "Recommended" : "")),
        every ? choice("own", "My own model or program", "A model file you have, or any program that turns a recording into text.", "", "") : null),
      every ? null : button("Other choices, or my own model\u2026", () => { all = true; draw(true); body.querySelector("input[type=radio]:checked")?.focus(); }, "", "b-ghost"),
      p(`This computer: ${view.computer}.${best ? ` ${best.name.replace(",", "")} is recommended because ${best.why}.` : " There is no official download for it, so use a program of your own."}${view.note ? ` ${view.note}` : ""}`, "muted"),
    ];
    if (picked === "own") {
      parts.push(el("div", { className: "form" },
        field("Model file", withBrowse(own.model, "model")),
        field("Program", withBrowse(own.program, "program")),
        field("Arguments for the program", own.args),
        p("A Whisper or Parakeet model (ggml-*.bin) needs nothing else: the right program is downloaded for it. For another program, {audio} is the recording, a WAV file, {model} your model file, and {output} a name it may write the words to, with .txt added. Without {audio} it starts when you press Dictate and is given the recording on its input. It should print the words, or write them.", "muted")));
    }
    if (now ? now.download : picked === "own" && setups.length) {
      parts.push(el("div", { className: "form" }, field("Install in", withBrowse(folderBox, "folder")),
        p(`${now ? `Needs ${size(now.room)} while installing. ` : ""}${Number.isFinite(view.free) ? `${size(view.free)} is free there. ` : ""}Every profile and VS Code window of yours on this computer can use it.`, "muted")));
    }
    if (now && now.files.length) {
      parts.push(el("details", {}, el("summary", { textContent: "What is downloaded" }),
        el("ul", {}, ...now.files.map((f) => el("li", { textContent: `${f.name}: ${f.file} from ${f.from}, ${size(f.size)}` }))),
        p("These are the official files. Each is checked against its published fingerprint before it is used.", "muted")));
    }
    const go = picked === "own" ? button("Check and use it", () => ask("own", { ...ownNow(), folder: folderBox.value }), "", "b-pri")
      : button(now && now.download ? "Download and install" : "Use it", () => ask("install", { setup: picked, folder: folderBox.value }), "", "b-pri");
    parts.push(el("div", { className: "row ss-acts" }, go,
      button(first ? "No, I don\u2019t want dictation" : "Not now", () => dlg.close(), first ? "Dictate stays beside the prompt box, and opens this whenever you want it." : "", "b-sec"),
      view.entomatical ? button("Copy my setup from Entomatical", () => ask("copy"), "Shows what it found there before anything is saved.", "b-ghost") : null));
    return parts;
  }

  const bar = el("progress", { max: 1, ariaLabel: "Download" }), barText = p("", "muted");
  function paintProgress() {
    const now = view.progress || {};
    if (now.total) { bar.max = now.total; bar.value = now.got; } else bar.removeAttribute("value");
    setText(barText, now.total ? `${now.what}: ${size(now.got)} of ${size(now.total)}` : `${now.what || "Starting"}\u2026`);
  }
  const drawInstalling = () => [p("Installing dictation"), bar, barText, p("You can close this. It goes on, and Dictate opens it again.", "muted"),
    el("div", { className: "row ss-acts" }, button("Cancel", () => ask("cancel"), "Stops, and keeps only what was already whole.", "b-sec"))];
  const drawChecking = () => [p("Checking that it runs on this computer\u2026"), p("The first start is the slowest one.", "muted"),
    el("div", { className: "row ss-acts" }, button("Cancel", () => ask("cancel"), "", "b-sec"))];
  function drawDone() {
    const timed = Number.isFinite(view.writing), slow = timed && view.writing > 5000, loading = timed ? view.took - view.writing : view.took;
    return [slow ? p(`${view.engine} runs, but slowly here: ten seconds of speech takes about ${seconds(view.writing)} to write. A smaller choice, or trying again when the computer is less busy, will be quicker.`, "ss-error")
        : p(timed ? `${view.engine} works. Ten seconds of speech takes about ${seconds(view.writing)} to write.` : `${view.engine} works. The check took ${seconds(view.took)}.`),
      loading > 5000 ? p(`${timed ? `Its model takes ${seconds(loading)} to load. That` : "Any loading"} happens while you speak, so only a sentence shorter than that waits for the rest of it.`, "muted") : null,
      field("Try it", tryBox),
      p("The same button is beside every prompt box. In a terminal, press F8.", "muted"),
      el("div", { className: "row ss-acts" }, dictateButton("setup", "b-sec"), button("Done", () => dlg.close(), "", "b-pri"), button("Choose another", () => ask("look"), "", "b-ghost"))];
  }

  // Drawn again when something it shows changed; the progress is only painted, so Cancel keeps focus.
  function draw(force) {
    const { progress, ...rest } = view, now = JSON.stringify([rest, picked, first, why]);
    if (force || now !== drawn) {
      const focus = document.activeElement, keep = focus && body.contains(focus) ? focus : null, value = keep && keep.type === "radio" ? keep.value : "";
      const parts = { installing: drawInstalling, checking: drawChecking, done: drawDone }[view.stage] || drawChoose;
      body.replaceChildren(...parts().filter(Boolean));
      if (value) body.querySelector(`input[type=radio][value="${cssEsc(value)}"]`)?.focus();
      else if (keep && keep.isConnected) keep.focus();
      drawn = JSON.stringify([rest, picked, first, why]);
    }
    if (view.stage === "installing") paintProgress();
  }

  function receive(m) {
    const { type, open, first: isFirst, why: reason, ...rest } = m, before = view;
    view = rest;
    if (open) { all = false; first = isFirst === true; why = typeof reason === "string" ? reason : ""; }
    // A box being typed in keeps its text; the editor's value goes in when it changes there.
    if (view.folder && view.folder !== before.folder) folderBox.value = view.folder;
    for (const key of Object.keys(own)) if (view.own && view.own[key] !== before.own?.[key]) own[key].value = view.own[key];
    if (view.stage !== "choose" || view.error) why = "";
    if (open) {
      openDialog(dlg);
      if (first) holdDialog(dlg); // a stray click on the board must not be remembered as "no"
      ask("look");
    }
    if (dlg.open) draw();
  }
  return { receive, box: () => (dlg.open && tryBox.isConnected ? tryBox : null) };
})();
