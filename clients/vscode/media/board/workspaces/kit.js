// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/workspaces/kit.js
// Changed: a recipe is saved in the look the command keeps for every client, and a workspace's lists in this
// board's own preferences. The review-round and settings entries of the tools dialog are taken out, and the
// More button names its task. The counts row has Snoozed N while Review tasks are snoozed out of the board
// (as the bar above the first four layouts has), which brings them back. A click on the shade behind New
// task is a click elsewhere, as in every layout (click-away.js). Everything else is as it was.
// Entomatica workspace author API. A registered theme is trusted extension source.
// Only data (never scripts, markup or CSS) comes from the user-editable recipes.
const Entomatica = (() => {
  const themes = new Map();
  const stored = savedDrafts.boardUi?.edition?.workspaces || {};
  const profiles = new Map(Object.entries(stored.profiles || {}));
  function loadProfiles(recipes) {
    for (const [id,recipe] of Object.entries(recipes)) {
      if (!themes.has(id)) continue;
      try {profiles.set(id,WorkspaceEditor.validate(themes.get(id),structuredClone(recipe)));}
      catch { /* A removed or incompatible recipe cannot replace a working one. */ }
    }
  }
  const views = new Map(Object.entries(stored.views || {}));
  function loadLists(saved) {
    for (const [id,lists] of Object.entries(saved)) {
      if (!themes.has(id) || !lists) continue;
      const view=views.get(id) || {};
      for (const [key,ids] of Object.entries(lists)) {
        if (!Object.hasOwn(view,key) && Array.isArray(ids) && ids.every(v=>typeof v==="string")) view[key]=[...new Set(ids)];
      }
      views.set(id,view);
    }
  }
  // Done cards arrive as summaries. Request details only for inspected tasks and visible full cards.
  const requested=new WeakSet();
  function ensureDetails(t) {
    if (!t?.summaryOnly || requested.has(t)) return;
    requested.add(t);
    send("hydrateCard",{id:t.id});
  }
  const order = ["needs-input", "review", "running", "queued", "done"];
  const names = { all: "All tasks", ...Object.fromEntries(order.map(k => [k, STATUS_INFO[k].word])) };
  let active, inspected = stored.inspected || "";
  const preferences = () => ({ profiles: Object.fromEntries(profiles), views: Object.fromEntries(views), inspected });
  const svg = (tag, attributes, ...children) => {
    const node = attrs(document.createElementNS(ICON_NS,tag),attributes);
    node.append(...children.filter(Boolean)); return node;
  };
  const shape = path => svg("svg", { class: "ws-icon", viewBox:"0 0 24 24", "aria-hidden": "true" }, svg("path", {d:path}));
  const logo = () => svg("svg",{class:"ws-emblem",viewBox:"0 0 36 36","aria-hidden":"true"},
    ...["#55e0df","#a887ff","#ff856c","#ffd36e"].map((fill,i) => svg("path",{
      d:"M16.5 16.5C6 16.5 2 13 2 2c10.4 0 14.5 4.3 14.5 14.5Z",fill, transform:"rotate("+i*90+" 18 18)" })));
  const box = (cls,...nodes) => el("div",{className:cls},...nodes);
  const text = (cls,value,tag="span") => el(tag,{className:cls,textContent:value ?? ""});
  function btn(label, run, cls="", glyph, key) {
    const b = el("button",{type:"button",className:"ws-btn "+cls,onclick:run,
      ...(key ? {data:{focusKey:key}} : {})},glyph,label ? text("",label) : null);
    return b;
  }
  function tool(label, glyph, run, key) {
    const b = btn("",run,"ws-tool",glyph,key);
    b.ariaLabel = b.title = label;
    return b;
  }
  const region = (cls,key,...kids) => el("div",{className:cls+" ws-scroll",data:{scroll:"ws-"+key}},...kids);
  const flags = t => ({id:t.id,status:columnOf(t),provider:providerKey(t)});
  const tint = (node,t) => { node.dataset.phase=columnOf(t);node.dataset.agent=providerKey(t);return node; };
  const status = t => tint(el("span",{className:"ws-state"},statusIcon(columnOf(t)),names[columnOf(t)]),t);
  const provider = t => tint(el("span",{className:"ws-agent"},text("ws-dot",""),providerLabel(t)),t);
  function title(t, onClick, cls="", label=t.title, key="tt") {
    const b = btn("",onClick,"tt ws-title "+cls,null,key+":"+t.id);
    b.title=t.title; b.ariaLabel=t.title+" · "+names[columnOf(t)];
    b.append(label);
    if (eaChanged(t)) {
      b.classList.add("ws-changed");
      b.title=b.ariaLabel=b.ariaLabel+" · Changed since you looked";
    }
    return b;
  }
  function item(t,cls,...kids) {
    const node = tint(el("div",{className:cls, data:flags(t)},...kids),t);
    // Summary clicks normally activate a provider. A theme must opt into that explicitly.
    node.addEventListener("click",e=>e.stopPropagation());
    return node;
  }
  function brief(t) {
    const line=statusLine(t);
    if (line.kind==="err" || t.waiting || t.interrupted || t.profileBlocked) return line.title || line.text;
    return eaQuestion(t) || ((turnEnded(t) || t.status==="done") && t.reply) || t.doing?.text || t.queueWait || line.text || t.prompt || "";
  }
  function actions(ui,t, {primary=true, open=true, stop=true, more=false}={}) {
    const a=ui.controls(t,false);
    const buttons=primary ? a.main.filter(b=>b.dataset.cardAction!=="answerPlanner" || !ui.question(t)) : [];
    if (open) buttons.push(ui.btn("Open task",()=>ui.open(t),"ws-open",ui.icon("right"),"inspect:"+t.id));
    if (stop && a.stop) buttons.push(a.stop);
    if (more) buttons.push(moreButton(t));
    return ui.item(t,"ws-actions",...buttons);
  }
  function taskInfo(ui,t, {question=true, prompt=false, facts=true}={}) {
    const {status,actions,tint,box,text,provider,brief}=ui;
    const evidence=ui.evidence(t);
    const answer = question && ui.question(t) && !boardUi.sel;
    const body = answer ? ui.answer(t) : text("ws-copy",brief(t),"p");
    return tint(box("ws-info",box("ws-overline",status(t),ui.age(t.updatedAt,"short")),
      text("ws-heading",t.title,"h2"),
      box("ws-by",provider(t),text("ws-model",ui.modelName(t)),...noticeChips(t)),
      prompt && t.prompt && t.prompt!==t.title ? text("ws-copy ws-request",t.prompt,"p") : null,body,BoardAgents.strip(t),
      facts && evidence && columnOf(t)==="review" ? text("ws-fact",evidence,"p") : null,
      actions(t,{primary:!answer,more:true})),t);
  }
  function capture() {
    if (active) return {id:active.def.id,inspected,filter:active.filter};
  }
  function restore(prior) {
    if (!prior || active?.def.id!==prior.id) return;
    inspected=prior.inspected;active.view.filter=prior.filter;
  }
  function openWorkspace(id,taskId) {
    if (!themes.has(id)) return;
    const task=renderTasksById.get(taskId);
    if (task) {
      const view=views.get(id) || {};
      // Clear only a conflicting local status. Keep board search, snoozes and review rounds intact.
      if (view.filter && view.filter!==columnOf(task)) view.filter="all";
      themes.get(id).reveal?.(view,task);
      views.set(id,view);
    }
    navigate(id,task);
    if (boardUi.compose) {
      if (isShown(promptBox)) promptBox.focus({preventScroll:true});
      return;
    }
    if (!task) return;
    // A global filter or a fully pinned Deck can exclude a card. Let the drawer show it without displacing a pin.
    if (active?.selected?.id!==task.id) {eaPeek(task);return;}
    firstShown('[data-focus-key="tt:'+cssEsc(task.id)+'"]')?.focus();
  }
  function navigate(id,task) {
    if (id && !knownLook(id)) return;
    if (task) inspected=task.id;
    else if (boardUi.sel) inspected=boardUi.sel;
    ea.look=id; ea.history.length=0; ea.undo=null;
    boardUi.sel=null; boardUi.filtersOpen=false; boardUi.accounts=false; boardUi.notifOpen=false;
    lookOverride=id || null;
    lastSyncedHostState=null;
    render(); saveBoardUi();
    announce(id ? eaLookName(id) : "Shared layout");
    (firstShown("[data-ws-switch][aria-pressed=true]") || eaLayout).focus({preventScroll:true});
  }
  function updateProfile(id,p) {
    const def=themes.get(id);
    const recipe=structuredClone(p ? WorkspaceEditor.validate(def,p) : WorkspaceEditor.base(def));
    profiles.set(id,recipe);
    saveLook({workspaces:{...(state.look?.workspaces || {}),[id]:recipe}});
    if (currentLook()===id) {
      LOOK_IMPLS[id].unmount(mounted?.slots); mounted=null;
      render();
    }
    saveBoardUi();
  }
  function createUI(def, root, mode) {
    const profile=WorkspaceEditor.resolve(def,profiles.get(def.id));
    const controller=new AbortController(), view=views.get(def.id) || {};
    views.set(def.id,view);
    const ui = {
      root, def, mode, profile, view, signal:controller.signal, controller,
      h:el, box, text, btn, tool, icon, shape, svg, region, item, title, tint, status, provider, names, logo,
      nav:()=>makeNav(ui), tools:()=>tools(ui), filters:()=>activeExtraFilterCount(),
      model:null, tasks:[], selected:null, rows:[], filter:"all",
      get host() {return state;}, get board() {return boardUi;},
      get inspected() {return inspected;},
      get narrow() {return mode==="narrow";},
      redraw:()=>render(), save:saveBoardUi, announce, place:syncChildren, visible:boardControlVisible, shows, isLive:t=>renderLiveSet.has(t.id),
      set(patch) {Object.assign(view,patch);saveBoardUi();render();},
      remember(lists) {saveBoardPref("ws."+def.id,lists);},
      select(t, focus=false) {
        if (!t) return;
        inspected=t.id;ea.seen.set(t.id,eaRevision(t));
        ensureDetails(t);
        saveBoardUi();render();
        if (focus) firstShown('[data-focus-key="tt:'+cssEsc(t.id)+'"]')?.focus();
      },
      scope(list,selected,choose=ui.select) {
        ui.sequence=list;ui.selected=selected;ui.choose=choose;
      },
      step(delta, list=ui.sequence) {
        if (!list.length) return;
        const i=list.findIndex(t=>t.id===ui.selected?.id);
        ui.choose(list[(i+delta+list.length)%list.length],true);
      },
      filterBy(key) {ui.set({filter:view.filter===key?"all":key});},
      clear:eaClear,
      open:t=>eaPeek(t), session:t=>openCard(t.id,{focus:true}), create:openComposer, close:closeCard,
      pin:t=>togglePin(t.id), pinned:t=>isPinned(t.id), changed:t=>eaChanged(t),
      phase:columnOf, symbol:t=>icon(STATUS_INFO[columnOf(t)].icon), agent:providerKey, providerName:providerLabel, modelName:agentModel,
      summary:summaryOf, age:ageSpan, time:clock, line:statusLine, question:eaQuestion,
      evidence:eaEvidence, answer:planFirstView, compact:summaryRow, full:memoCard, controls:cardActions,
      actions:(t,opts)=>actions(ui,t,opts), info:(t,opts)=>taskInfo(ui,t,opts), brief, parent:t=>renderTasksById.get(t.parentId), children:t=>ui.rows.filter(child=>child.parentId===t.id),
      switch:navigate, dialog:openDialog, customize:()=>WorkspaceEditor.open(ui),
      paint(node,...kids) {scrollDirty=true;node.replaceChildren(...kids.filter(x=>x!=null));},
      scroll(node,top=0) {
        // Apply intentional navigation after the shared shell restores scroll for background updates.
        queueMicrotask(()=>{if (node.isConnected) node.scrollTop=node._scrollTop=top;});
      },
      mountCard(node,t,options={}) {ensureDetails(t);ui.full(node,t,options,null,"empty");},
    };
    return Object.assign(ui,def.components?.(ui));
  }
  const originalLayouts = () => LOOK_NAMES.filter(id => !themes.has(id));
  function makeNav(ui) {
    const tabs = el("nav",{className:"ws-tabs",ariaLabel:"Workspaces"});
    const lanes=ui.btn(eaLookName("lanes"),()=>ui.switch("lanes"),"ws-tab ws-lanes",icon("layout"),"workspace:lanes");
    lanes.dataset.wsSwitch="lanes";
    lanes.title="Switch to the Lanes multi-column Kanban view.";
    const more=el("select",{ariaLabel:"Board layouts",title:"Switch this view to another board layout, or follow the shared board layout."});
    fillSelect(more,[...originalLayouts().map(id=>[id,eaLookName(id)]),["","Shared layout"]]);
    more.selectedIndex=-1;
    more.onchange=()=>ui.switch(more.value);
    tabs.append(box("ws-originals",lanes,box("ws-layout-list",icon("down"),more)));
    for (const d of themes.values()) {
      const b=ui.btn(profiles.get(d.id)?.name || d.name,()=>ui.switch(d.id),"ws-tab",ui.shape(d.mark),"workspace:"+d.id);
      b.dataset.wsSwitch=d.id;
      b.title=d.description;
      b.setAttribute("aria-pressed",String(d===ui.def));
      tabs.append(b);
    }
    return tabs;
  }
  function tools(ui) {
    const chooser=el("dialog",{className:"vs ws-dialog ws-tools",ariaLabel:"Workspace controls"});
    const run=fn=>()=>{chooser.close();fn();};
    const x=tool("Close",icon("x"),()=>chooser.close());
    const theme=themeButton(false);
    theme.addEventListener("click",()=>chooser.close());
    chooser.append(box("ws-tools-title",text("","Workspace controls","h2"),x),
      box("ws-tool-list",btn("Customize",run(ui.customize),"",icon("filter")),btn("Controls",run(eaShowControls),"",icon("gear")),
        btn("Accounts",run(()=>toggleAccounts(true)),"",icon("goal")),theme),
      text("ws-kicker","Board layouts","h3"),box("ws-tool-list",...originalLayouts().map(id=>
        btn(eaLookName(id),run(()=>navigate(id)),"",icon("layout"))),btn("Shared layout",run(()=>navigate("")))),
      text("ws-kicker","Keyboard shortcuts","h3"),text("ws-shortcuts",Object.entries(ui.profile.keys).map(([action,k])=>k+"  "+action).join("      ")+"      J / K  move      P  peek","p"));
    const archived=cachedArchivedRuns({});
    if (archived) chooser.append(archived);
    chooser.addEventListener("close",()=>chooser.remove(),{once:true});
    openDialog(chooser);
  }
  function build(ui) {
    const {profile:p,def:d,root,box,text,tool,btn,icon}=ui;
    for (const [k,v] of Object.entries(p.colors)) root.style.setProperty("--w-"+k,v);
    root.style.setProperty("--w-size",p.textSize+"px");
    root.style.setProperty("--w-space",p.density==="compact"?"0.74":p.density==="roomy"?"1.24":"1");
    Object.assign(root.dataset,{workspace:d.id,inspector:p.inspector,composer:p.composer,type:p.font,nav:p.navigation});
    const counts=box("ws-counts"), utilities=box("ws-utilities",usageStrip,notifTopCtrl(),chatTopCtrl(),mlTopCtrl());
    const activity=box("ws-notices",noticeBox,mlCrownCtrl());
    const back=tool("Back",icon("left"),eaReturn,"ws-back");
    back.title="Return to the previous card or view.";
    const undo=btn("Undo clear",()=>eaUndo.click(),"ws-undo",icon("refresh"),"ws-undo");
    undo.title="Restore the search query and filters you just cleared.";
    const create=newTaskBtn();create.prepend(icon("plus"));create.classList.add("ws-create");
    const widgets={
      brand:box("ws-brand",ui.logo(),text("","Entomatica","strong")),
      tabs:ui.nav(),search:searchBox,create,
      customize:btn("Customize",ui.customize,"ws-custom",icon("filter"),"ws-customize"),
      tools:tool("Tools",icon("more"),ui.tools,"ws-tools"),
      history:box("ws-history",back,undo), counts, utilities, activity,
    };
    widgets.customize.ariaLabel="Customize";
    widgets.customize.title="Customize colors, density, sort order, and panels for this workspace layout.";
    widgets.tools.title="Open workspace tools: Customize, Controls, Accounts, layout switcher, and keyboard shortcuts.";
    Object.assign(widgets,d.widgets?.(ui,widgets));
    const header=el("header",{className:"ws-header"},widgets.brand,widgets.tabs,widgets.history,...p.toolbar.map(k=>widgets[k]));
    const footer=el("footer",{className:"ws-footer"},widgets.counts,widgets.utilities);
    const main=region("ws-main","canvas"), blank=box("ws-blank"), stage=box("ws-stage",main,blank);
    const frame=box("ws-frame",header,widgets.activity,stage,footer);
    const drawer=layerDrawer("Task details","ws-detail",ui.narrow,closeCard);
    const composer=layerModal("New task","ws-composer");
    composer.box.append(el("div",{className:"pop-body",data:{scroll:"ws-compose"}},composerBox));
    const slots={header,footer,main,blank,frame,stage,drawer,composer,widgets,back,undo,counts:widgets.counts};
    Object.assign(ui,{slots,widgets,main,detail:drawer.body,composer:composerBox});
    root.append(frame,drawer.el,composer.shade,composer.box);
    d.arrange?.(ui,slots);
    d.compose?.(ui,composerBox);
    ui.parts=d.mount?.(ui,main) || {};
    return ui;
  }
  function draw(ui,model) {
    const {def:d,slots:s,profile:p,view,btn,text,icon}=ui;
    ui.model=model;
    ui.rows=p.order.flatMap(key=>model.byKey[key].cards);
    ui.filter=order.includes(view.filter)?view.filter:"all";
    ui.tasks=ui.rows.filter(t=>ui.filter==="all" || columnOf(t)===ui.filter);
    if (p.sort==="recent") ui.tasks.sort((a,b)=>(parseTs(b.updatedAt)||sinceMs(b))-(parseTs(a.updatedAt)||sinceMs(a)));
    if (p.sort==="title") ui.tasks.sort((a,b)=>a.title.localeCompare(b.title));
    if (d.order) ui.tasks=d.order(ui,ui.tasks);
    ui.scope(ui.tasks,ui.tasks.find(t=>t.id===inspected) || ui.tasks[0] || null);
    const snoozed=model.snoozed || [];
    const sig=JSON.stringify([model.counts,ui.filter,model.roundHeld,boardUi.query,activeExtraFilterCount(),snoozed.map(t=>t.id+":"+boardUi.snoozes[t.id]?.until)]);
    if (s.countSig!==sig) {
      s.countSig=sig;
      s.counts.replaceChildren(...["all",...p.order].map(k=>{
        const b=btn(names[k],()=>ui.filterBy(k),"ws-filter",k==="all"?null:statusIcon(k),"ws-filter:"+k);
        b.title=k==="all"?STATUS_TIPS.all:`Filter this workspace to ${names[k]} cards. ${STATUS_TIPS[k]||""}`.trim();
        b.append(text("ws-count",model.counts[k]));b.dataset.phase=k;
        b.setAttribute("aria-pressed",String(ui.filter===k));return b;
      }));
      if (model.roundHeld) {
        const nextBtn=btn("Next round · "+model.roundHeld.total,advanceReviewRound);
        nextBtn.title="Bring waiting Needs you and Review cards into the active batch.";
        const unfreezeBtn=btn("Unfreeze",toggleReviewRound);
        unfreezeBtn.title="Stop holding newly arriving cards out of Review and Needs you.";
        s.counts.append(nextBtn,unfreezeBtn);
      }
      // The Review tasks snoozed out of every look, as the bar above the first four says (bar.js,
      // eaSnoozed): a click brings them back now.
      if (snoozed.length) {
        const z=btn("Snoozed "+snoozed.length,()=>wakeTasks(snoozed.map(t=>t.id)),"ws-snoozed",icon("clock"),"ws-snoozed");
        z.title="Snoozed out of Review: "+snoozed.map(t=>"#"+t.id+" "+t.title+", until "+stamp(boardUi.snoozes[t.id].until)).join("; ")+". Click to show "+(snoozed.length===1?"it":"them")+" again now.";
        s.counts.append(z);
      }
      if (boardUi.query || activeExtraFilterCount()) {
        const clr=btn("Clear filters",()=>ui.clear(),"",icon("x"));
        clr.title="Clear search text and all active filters.";
        s.counts.prepend(clr);
      }
    }
    s.back.hidden=!ea.history.length;s.undo.hidden=!ea.undo;
    s.main.hidden=!ui.tasks.length;s.blank.hidden=!!ui.tasks.length;
    if (!ui.tasks.length) {
      const empty = model.empty && !model.setup;
      const message = !snapshotReady ? state.error || "Loading board…" : model.setup ? "" : empty ? "Your first task" :
        model.roundHeld?.total ? "Review round frozen" : "No matching tasks";
      const archive=cachedArchivedRuns(s);
      const elements=[text("",message,"h2"),empty ? emptyState() :
        snapshotReady && !model.setup ? btn("Clear filters",ui.clear,"",icon("filter")) : null,
        archive].filter(Boolean);
      s.blank.replaceChildren(...(d.empty?.(ui,elements) || elements));
    } else {
      d.render(ui,ui.parts);
      ensureDetails(ui.selected);
    }
    if (s.open!==model.open?.id) {s.open=model.open?.id; ui.scroll(s.drawer.body);}
    if (d.detail) d.detail(s.drawer.body,model.open,ui);
    else ui.mountCard(s.drawer.body,model.open);
    showLayer(s.drawer.el,!!model.open&&!boardUi.compose);
    showLayer(s.composer.box,boardUi.compose);showLayer(s.composer.shade,boardUi.compose);
    d.afterRender?.(ui);
  }
  function unmount(ui) {
    if (!ui || ui.signal.aborted) return;
    ui.controller.abort();ui.def.unmount?.(ui);
    for (const k of [...Object.keys(ui.profile.colors),"size","space"]) ui.root.style.removeProperty("--w-"+k);
    for (const k of ["workspace","inspector","composer","type","nav"]) delete ui.root.dataset[k];
    if (active===ui) active=null;
  }
  function key(e) {
    if (!active || e.defaultPrevented || e.shiftKey || e.isComposing || e.target.closest?.(".card,dialog,.xterm,[role=menu]")) return false;
    if (active.def.key?.(active,e)) return true;
    const command=Object.keys(active.profile.keys).find(k=>active.profile.keys[k]===e.key);
    if (!command || e.repeat && !["next","previous"].includes(command)) return false;
    const ui=active;
    if (command==="next") ui.step(1);
    if (command==="previous") ui.step(-1);
    if (command==="open" && ui.selected) ui.open(ui.selected);
    if (command==="create") ui.create();
    if (command==="search") openSearch();
    if (command==="customize") ui.customize();
    return true;
  }
  function register(def) {
    if (!/^[a-z][a-z0-9-]*$/.test(def.id) || LOOK_NAMES.includes(def.id) || typeof def.render!=="function") throw Error("Invalid or duplicate workspace");
    LOOK_NAMES.push(def.id);themes.set(def.id,def);
    registerLook(def.id,{
      workspace:def, mount(root,mode) {return active=build(createUI(def,root,mode));},
      update(model,mode,ui) {draw(ui,model);}, key, unmount,
      search:()=>true,cardOverlay:()=>true,toggleOpen:false,reviewRound:true,
    });
  }
  return {register,themes,preferences,navigate,openWorkspace,capture,restore,loadProfiles,loadLists,updateProfile,box,text,btn,tool,shape,svg,logo};
})();
window.Entomatica = Entomatica;
