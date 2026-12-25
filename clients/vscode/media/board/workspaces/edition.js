// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/workspaces/edition.js
// Changed: nothing but this note.
// Edition · build a personal reading list, independent of task status and board pins.
Entomatica.register({
  id:"edition",name:"Edition",description:"Read the day's work, answer questions and save a personal reading list.",
  mark:"M3 5h7l2 2 2-2h7v14h-7l-2 2-2-2H3zM12 7v13M6 9h3M6 12h3M15 9h3M15 12h3",
  colors:{background:"#f6f0df",surface:"#fffaf0",ink:"#20291f",muted:"#615e52",button:"#fffaf0",accent:"#b4321b",
    "needs-input":"#b4321b",running:"#176277",review:"#076347",queued:"#693a8f",done:"#525851",
    claude:"#9e421a",codex:"#136174",grok:"#07543c",antigravity:"#6a398f"},
  defaults:{font:"serif",textSize:17,inspector:"left"},
  reveal(view,task) {
    if (view.reading && !view.saved?.includes(task.id)) view.reading=false;
  },
  options:{columns:{label:"Column order",values:["story first","headlines first"]},headlines:{label:"Headline style",values:["classic","italic"]}},
  mount(ui,main) {
    const {box,region,text,h}=ui;
    const lead=region("ed-article","story"), index=region("ed-index","headlines");
    const date=h("time",{className:"ed-date"}), stats=box("ed-stats");
    const masthead=box("ed-mast",date,text("ed-paper","The Daily Brief","h1"),stats);
    const page=box("ed-page",masthead,box("ed-body",lead,index));
    page.dataset.headline=ui.profile.options.headlines;
    if(ui.profile.options.columns==="headlines first")page.classList.add("ed-reversed");
    main.append(page);
    return {lead,index,date,stats};
  },
  render(ui,v) {
    const {box,btn,h,text,title,item,provider,status,profile,view,paint}=ui;
    const saved=new Set(view.saved || []);
    const reading=ui.tasks.filter(t=>saved.has(t.id)).sort((a,b)=>view.saved.indexOf(a.id)-view.saved.indexOf(b.id));
    const stories=view.reading?reading:ui.tasks;
    const lead=stories.includes(ui.selected)?ui.selected:stories[0], current=stories.indexOf(lead);
    const bookmark=ui.shape("M6 4h12v17l-6-5-6 5Z");
    const go=(t,focus=false)=>{ui.select(t,focus);ui.scroll(ui.main);};
    ui.scope(stories,lead,go);
    const count=ui.model.counts;
    const now=new Date();
    paint(v.date,text("",now.toLocaleDateString(undefined,{weekday:"long"}),"strong"),
      text("",now.toLocaleDateString(undefined,{month:"long",day:"numeric",year:"numeric"})));
    paint(v.stats,text("",count["needs-input"]+" awaiting input","strong"),text("",count.review+" for review"));
    const all=btn("All stories",()=>ui.set({reading:false}),"",null,"ed-all");
    const savedTab=btn("Reading list ("+reading.length+")",()=>ui.set({reading:true}),"",bookmark,"ed-saved");
    all.setAttribute("aria-pressed",String(!view.reading));savedTab.setAttribute("aria-pressed",String(!!view.reading));
    const titles=stories.map((t,i)=>{
      const entry=title(t,()=>go(t),"ed-link",box("ed-headline",text("ed-ordinal",String(i+1).padStart(2,"0")),
        box("ed-storyline",box("ed-strap",status(t),saved.has(t.id)?bookmark.cloneNode(true):null,ui.age(t.updatedAt,"short")),
          text("ed-title",t.title,"strong"),text("ed-deck",ui.brief(t).slice(0,144)))));
      entry.setAttribute("aria-pressed",String(t===lead));
      return item(t,"ed-story",entry);
    });
    paint(v.index,box("ed-sections",all,savedTab),...titles);
    if (!lead) {
      paint(v.lead,box("ed-none",text("","No saved tasks","h2"),btn("Show all stories",()=>ui.set({reading:false}))));
      return;
    }
    const t=lead,has=saved.has(t.id);
    const save=btn(has?"Saved":"Save for later",()=>{
      if (has) saved.delete(t.id);else saved.add(t.id);
      ui.set({saved:[...saved]});
      ui.remember({saved:view.saved});
    },"ed-save",bookmark.cloneNode(true),"ed-save");
    save.setAttribute("aria-pressed",String(has));
    if(has)save.ariaLabel=save.title="Remove from reading list";
    const step=n=>go(stories[(current+n+stories.length)%stories.length]);
    const article=ui.tint(h("article",{className:"ed-lead"}),t);
    const next=btn("Next story",()=>step(1),"ed-next",ui.icon("right"),"ed-next");
    const previous=ui.tool("Previous story",ui.icon("left"),()=>step(-1),"ed-prev");
    previous.disabled=next.disabled=stories.length<2;
    const kicker=box("ed-kicker",status(t),text("ed-position",(current+1)+" / "+stories.length),save);
    const by=box("ed-byline",provider(t),text("",ui.modelName(t)),ui.age(t.updatedAt,"short"));
    const question=ui.question(t)&&!ui.board.sel;
    const request=t.prompt && t.prompt!==t.title && t.prompt!==ui.brief(t) ? text("ed-request",t.prompt,"blockquote"):null;
    const evidence=ui.evidence(t);
    const notes=box("ed-notes",text("","Source notes","h3"));
    if(t.branch)notes.append(box("ed-note",ui.icon("branch"),t.branch));
    if(evidence)notes.append(box("ed-note",ui.icon("file"),evidence));
    if(t.obsidian?.note)notes.append(box("ed-note",ui.icon("clip"),t.obsidian.note));
    if(t.asana?.name)notes.append(box("ed-note",ui.icon("clip"),t.asana.name));
    if(ui.parent(t))notes.append(btn(ui.parent(t).title,()=>ui.open(ui.parent(t)),"",ui.icon("left")));
    const content=question ? ui.answer(t) : text("ed-prose",ui.brief(t),"p");
    article.append(kicker,text("ed-head",t.title,"h2"),by,...[request,content,BoardAgents.strip(t),ui.actions(t,{primary:!question,more:true}),
      notes.children.length>1?notes:null,box("ed-footer",previous,next)].filter(Boolean));
    paint(v.lead,article);
    if(v.last!==t.id){ui.scroll(v.lead);v.last=t.id;}
  },
});
