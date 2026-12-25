// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/workspaces/deck.js
// Changed: a snooze counts as a filter (the board's model.snoozed, where the original read its own list),
// so Review tasks snoozed out of the board do not move the saved deck.
// Deck · fixed addresses for live sessions. Locks are local to this view, never board pins.
Entomatica.register({
  id:"deck",name:"Deck",description:"Monitor multiple sessions. Lock a slot, swap tasks or expand one.",
  mark:"M3 3h8v8H3zM14 3h7v5h-7zM3 14h8v7H3zM14 11h7v10h-7z",
  colors:{background:"#101414",surface:"#1b2121",ink:"#f6f8ee",muted:"#adbbb5",accent:"#dcfb68",button:"#0e1512",
    "needs-input":"#ff956d",review:"#bc9bff",running:"#54e8be",queued:"#8abaff",done:"#bec7cb",
    claude:"#ff9972",codex:"#64c6ff",grok:"#5aedb7",antigravity:"#ccafff",
    one:"#ff936e",two:"#67e6c0",three:"#bc9aff",four:"#b9d6ff"},
  defaults:{font:"mono",density:"compact",composer:"right"},
  options:{count:{label:"Monitor count",values:["four","two","one"]},content:{label:"Default content",values:["summary","full card"]}},
  key(ui,e) {
    if (e.repeat || !/^[1-4]$/.test(e.key))return false;
    const t=ui.parts.slots[Number(e.key)-1];
    if (!t)return false;
    ui.parts.pick(t);return true;
  },
  mount(ui,root) {
    const {box,region}=ui;
    const shelf=region("dk-shelf","deck-shelf"),bar=box("dk-bar"),wall=box("dk-wall");
    root.append(box("dk-grid",shelf,box("dk-bench",bar,wall)));
    return {shelf,bar,wall,slots:[],panels:new Map()};
  },
  render(ui,v) {
    const {box,btn,h,icon,tool,item,paint,text,title,view,profile}=ui;
    const tasks=ui.tasks, map=new Map(tasks.map(t=>[t.id,t]));
    const capacity={four:4,two:2,one:1}[profile.options.count], max=Math.min(tasks.length,capacity);
    const locked=new Set(view.locked||[]), toggled=new Set(view.toggled||[]);
    const filtered=ui.filter!=="all" || !!(ui.board.query || ui.filters() || ui.model.roundHeld || ui.model.snoozed?.length);
    const slots=Array.from({length:max},(_,i)=>map.get(view.slots?.[i]));
    const candidates=[...new Set([ui.selected,...profile.order.map(k=>tasks.find(t=>ui.phase(t)===k)),...tasks])].filter(t=>t && !slots.includes(t));
    for(let i=0;i<max;i++) if (!slots[i])slots[i]=candidates.shift();
    let index=Math.min(view.active||0,max-1);
    const free=()=>locked.has(slots[index]?.id)?slots.findIndex(t=>!locked.has(t.id)):index;
    if (v.last!==ui.selected.id) {
      const found=slots.indexOf(ui.selected);
      if (found>=0) index=found;
      else if (ui.inspected===ui.selected.id && !view.slots?.includes(ui.selected.id) && free()>=0) {index=free();slots[index]=ui.selected;}
    }
    v.slots=slots;
    v.last=ui.selected.id;
    function assign(target) {
      // A smaller monitor count hides the other assignments. Picking a hidden card swaps its old slot.
      const next=[...(view.slots||[])];
      slots.forEach((t,i)=>{
        const prior=next.indexOf(t.id,max);
        if(prior>=0)next[prior]=next[i];
        next[i]=t.id;
      });
      view.slots=next.filter(Boolean);
      view.active=target;
    }
    if(!filtered)assign(index);
    const remember=()=>ui.remember({slots:view.slots||[],locked:[...locked],toggled:[...toggled]});
    const noSpace=()=>{v.notice.textContent="All slots are pinned. Unpin one to replace it.";};
    function pick(t) {
      let target=slots.indexOf(t);
      if(target<0) {
        target=free();
        if(target<0)return noSpace();
        slots[target]=t;
      }
      if(!filtered) {assign(target);remember();}
      v.last=null;ui.select(t);
      v.wall.querySelector(".dk-hot")?.scrollIntoView({block:"nearest",inline:"nearest"});
    }
    v.pick=pick;
    ui.scope(tasks,slots[index],pick);
    const flip=(key,set,id)=>{if(set.has(id))set.delete(id);else set.add(id);ui.set({[key]:[...set]});remember();};
    function pin(t,i) {
      // Filtered results temporarily fill empty monitors. Only an explicit pin changes the saved deck.
      if(filtered && !locked.has(t.id) && !view.slots?.includes(t.id)) {
        const next=[...(view.slots||[])];
        let at=locked.has(next[i]) ? 0 : i;
        while(at<capacity && locked.has(next[at]))at++;
        if(at>=capacity)return noSpace();
        next[Math.min(at,next.length)]=t.id;
        view.slots=next;
      }
      flip("locked",locked,t.id);
    }
    const solo=view.solo && max>1;
    const expand=(t,i)=>{view.solo=!solo;view.active=i;v.last=null;ui.select(t);};
    const message=v.notice=h("span",{role:"status",className:"dk-message",textContent:"Click a session to put it in the selected slot."});
    paint(v.bar,text("","Session deck","h1"),message,text("dk-keys","1 – "+max+"   /   Select slot"));
    const number=i=>String(i+1).padStart(2,"0");
    const entries=tasks.map(t=>{
      const i=slots.indexOf(t),chosen=i===index;
      const b=title(t,()=>pick(t),"dk-pick",box("dk-menu-row",
        text("dk-num",i>=0?number(i):"+"),box("dk-label",text("",t.title,"strong"),box("dk-line",ui.status(t),text("",ui.providerName(t))))));
      b.setAttribute("aria-pressed",String(chosen));
      const entry=item(t,"dk-entry"+(chosen?" dk-chosen":""),b);
      if (i>=0) entry.dataset.slot=i;
      return entry;
    });
    paint(v.shelf,box("dk-shelf-head",text("","Sessions","h2"),text("",tasks.length)),...entries);
    v.wall.dataset.count=solo?1:max;

    const nodes=[];
    for (const [i,t] of slots.entries()) {
      if (solo && i!==index)continue;
      let rec=v.panels.get(t.id);
      if(!rec) {
        const head=box("dk-head"),body=ui.region("dk-screen","deck-"+t.id),foot=box("dk-foot");
        const panel=ui.tint(h("section",{className:"dk-monitor",ariaLabel:t.title},head,body,foot),t);
        rec={panel,head,body,foot};v.panels.set(t.id,rec);
      }
      const {panel,head,body,foot}=rec;
      const full=(profile.options.content==="full card")!==toggled.has(t.id);
      panel.dataset.slot=i;panel.ariaLabel=t.title;panel.classList.toggle("dk-hot",index===i);
      ui.tint(panel,t);
      const lock=tool(locked.has(t.id)?"Unpin":"Pin to deck",icon("pin"),()=>pin(t,i),"lock:"+t.id);
      lock.setAttribute("aria-pressed",String(locked.has(t.id)));
      const change=btn(full?"Summary":"Full card",()=>flip("toggled",toggled,t.id),"dk-mode",icon("term"),"content:"+t.id);
      const choose=btn(number(i)+"  /  "+ui.providerName(t),()=>pick(t),"dk-address",null,"slot:"+t.id);
      choose.setAttribute("aria-pressed",String(index===i));
      paint(head,choose,lock,change,max>1?btn(solo?"All sessions":"Solo",()=>expand(t,i),"dk-solo",null,"solo:"+t.id):null);
      if (full && ui.model.open?.id!==t.id) {
        ui.mountCard(body,t);
        foot.hidden=true;
      } else {
        const line=ui.brief(t), question=ui.question(t);
        const prompt=t.prompt && t.prompt!==t.title && t.prompt!==line ? box("dk-stream dk-input",text("dk-prompt",">"),text("",t.prompt,"p")):null;
        const outcome=box("dk-stream",ui.symbol(t),text("",line || ui.line(t).text,"p"));
        const titleLine=btn(t.title,()=>ui.open(t),"dk-heading",null,"screen:"+t.id);
        const screen=box("dk-summary",box("dk-meta",ui.status(t),text("",ui.modelName(t)),ui.age(t.updatedAt,"short")),titleLine,prompt,outcome,BoardAgents.strip(t));
        if (!question && ui.phase(t)==="review" && ui.evidence(t)) screen.append(text("dk-result",ui.evidence(t)));
        paint(body,screen);
        paint(foot,ui.actions(t,{primary:!question}));foot.hidden=false;
      }
      nodes.push(panel);
    }
    for(const [id,rec] of v.panels) if(!nodes.includes(rec.panel))v.panels.delete(id);
    ui.place(v.wall,nodes);
  },
});
