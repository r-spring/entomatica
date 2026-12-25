// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/workspaces/tracks.js
// Changed: added a "Current sessions" default to the time-window selector that shows only non-Done tasks and fits the timeline to their events.
// Tracks · a scrubber for observations, not an estimate of agent runtime.
Entomatica.register({
  id:"tracks",name:"Tracks",description:"Move through recorded events and inspect overlapping sessions.",
  mark:"M3 4h18M3 9h8m4 0h6M3 14h5m3 0h8M3 19h10M15 3v18",
  colors:{background:"#141619",surface:"#202226",ink:"#f5f5f2",muted:"#b8bec8",accent:"#ffda46",button:"#181818",
    "needs-input":"#ff9067",review:"#6ce5a8",running:"#52c4ff",queued:"#c8a3ff",done:"#acb5c0",
    claude:"#ff9472",codex:"#62b9ff",grok:"#6ee2af",antigravity:"#cb9fff"},
  defaults:{density:"compact",composer:"bottom",inspector:"wide",navigation:"left"},
  reveal(view,task) {view.event=null;if ((view.window===undefined || view.window==="current") && task && columnOf(task)==="done") view.window=0;},
  options:{color:{label:"Track color",values:["status","provider"]},labels:{label:"Time labels",values:["clock","elapsed"]}},
  mount(ui,main) {
    const {box,region}=ui;
    const bar=box("tr-bar"), timeline=region("tr-scroll","tracks"), summary=region("tr-selected","selected"), log=region("tr-log","events");
    main.append(box("tr-studio",bar,timeline,box("tr-console",log,summary)));
    return {bar,timeline,summary,log};
  },
  render(ui,v) {
    const {profile,box,h,btn,tool,icon,text,item,title,paint,view}=ui;
    const now=Date.now();
    const hasFixedWindow=(typeof view.window==="number" || (typeof view.window==="string" && view.window!=="")) && [0,3600000,86400000].includes(Number(view.window));
    const currentOnly=!hasFixedWindow;
    const windowMs=currentOnly?0:Number(view.window);
    const windowValue=currentOnly?"current":String(windowMs);
    const tasks=currentOnly?ui.tasks.filter(task=>ui.phase(task)!=="done"):ui.tasks;
    const t=tasks.includes(ui.selected)?ui.selected:tasks[0]||null;
    ui.scope(tasks,t);
    const records=tasks.map(task=>{
      const points=new Map(), add=(at,word,recorded=false)=>{
        const time=typeof at==="number"?at:Date.parse(at);
        if(!Number.isFinite(time) || time<=0 || !word)return;
        const same=points.get(time);
        if(!same)points.set(time,{task,time,word});
        else if(recorded && same.word!==word)same.word+=" · "+word;
      };
      if (ui.visible("activity")) {
        // Board.timelineOf returns {t, text}. Keep distinct observations sharing a millisecond together.
        if (ui.shows("timeline")) for (const entry of task.timeline||[]) {
          if (typeof entry.text!=="string") continue;
          const word=entry.t ? entry.text.replace(/^\d{2}:\d{2}:\d{2} /,"") : entry.text;
          add(entry.t ?? entry.at,word,true);
        }
        add(task.doing?.at,task.doing?.text || "Latest activity");
        add(task.lastEventAt,"Latest activity");
      }
      add(task.createdAt,"Created");
      add(task.statusAt,"Status changed");add(task.updatedAt,"Updated");
      return {task,points:[...points.values()].sort((a,b)=>a.time-b.time)};
    });
    const all=records.flatMap(r=>r.points).sort((a,b)=>a.time-b.time);
    const latest=all.at(-1)?.time || now;
    const end=windowMs?now:latest;
    const begin=windowMs?now-windowMs:Math.min(end-60000,all[0]?.time || end-60000);
    const span=end-begin;
    const within=o=>o.time>=begin&&o.time<=end;
    const events=all.filter(within);
    const visible=events.filter(e=>!view.solo||e.task===t);
    const event=visible.find(o=>o.task===t&&o.time===view.event) || visible.findLast(o=>o.task===t);
    const index=visible.indexOf(event), pos=at=>Math.min(100,Math.max(0,100*(at-begin)/span));
    const clock={hour:"2-digit",minute:"2-digit",hourCycle:"h23"};
    const date=time=>formatHostDate(time,ui.host,"toLocaleString",{month:"short",day:"numeric",...clock});
    const fmt=time=>profile.options.labels==="elapsed" ? "+"+Math.round((time-begin)/60000)+"m" :
      span>=86400000?date(time):formatHostDate(time,ui.host,"toLocaleTimeString",clock);
    const eventLabel=o=>date(o.time)+" · "+o.word+" · "+o.task.title;
    const go=o=>{
      if (!o)return;
      view.event=o.time;ui.select(o.task);
      v.timeline.querySelector(".tr-on")?.scrollIntoView({block:"nearest",inline:"nearest"});
    };
    const timeBox=h("output",{className:"tr-clock",textContent:event?fmt(event.time):"—"});
    const prev=tool("Previous event",icon("left"),()=>go(visible[index<0?visible.length-1:index-1]),"tr-prev");
    const next=tool("Next event",icon("right"),()=>go(visible[index+1]),"tr-next");
    prev.disabled=!visible.length||index===0;next.disabled=!visible.length||index===visible.length-1;
    const seek=h("input",{type:"range",min:0,max:Math.max(0,visible.length-1),value:Math.max(index,0),disabled:visible.length<2,
      data:{focusKey:"tr-seek"},ariaLabel:"Choose recorded event"});
    seek.setAttribute("aria-valuetext",event?eventLabel(event):"No recorded events");
    seek.oninput=()=>{const o=visible[seek.valueAsNumber];if (o) {timeBox.textContent=fmt(o.time);seek.setAttribute("aria-valuetext",eventLabel(o));}};
    seek.onchange=()=>go(visible[seek.valueAsNumber]);
    const parseWindow=value=>value==="current"?"current":Number(value);
    const range=h("select",{ariaLabel:"Time window",className:"tr-window",data:{focusKey:"tr-window"},onchange:e=>ui.set({window:parseWindow(e.target.value),event:null})},
      ...[["current","Current sessions"],[0,"Fit all"],[3600000,"Last hour"],[86400000,"Last 24 hours"]].map(([val,label])=>h("option",{value:String(val),textContent:label,selected:String(val)===windowValue})));
    paint(v.bar,box("tr-brand",ui.shape(ui.def.mark),text("","Timeline","h1")),box("tr-controls",prev,timeBox,next,seek),range);
    const ticks=ui.narrow?2:span>86400000?4:8;
    const scale=box("tr-scale",...Array.from({length:ticks+1},(_,i)=>text("",fmt(begin+span*i/ticks))));
    const head=box("tr-head",text("tr-heading",tasks.length+(tasks.length===1?" session":" sessions")),scale);
    const rows=records.map(({task,points},i)=>{
      const start=points[0]?.time, stop=points.at(-1)?.time;
      const lane=box("tr-lane"), valid=points.length && start<=end && stop>=begin;
      if (valid) {
        const band=btn("",()=>ui.select(task),"tr-band",null,"tr-band:"+task.id);
        band.ariaLabel=task.title+" · "+date(start)+" – "+date(stop);
        band.title=band.ariaLabel+" · Time span between recorded events, including gaps";
        band.style.left=pos(start)+"%";band.style.width=(pos(stop)-pos(start))+"%";
        // Put the caption in the longest uninterrupted gap. The event markers always win.
        if (!ui.narrow && stop>start) {
          const edges=points.map(o=>pos(o.time));
          if(event && event.time>start && event.time<stop)edges.push(pos(event.time));
          edges.sort((a,b)=>a-b);
          let space=0,x=0;
          for(let j=1;j<edges.length;j++) {
            const gap=edges[j]-edges[j-1];
            if (gap>space) {space=gap;x=edges[j-1];}
          }
          if (space>0) {
            const gap=box("tr-gap",text("tr-label-text",ui.providerName(task)+"  /  "+ui.names[ui.phase(task)]));
            const fraction=100/(pos(stop)-pos(start));
            gap.style.left=(x-pos(start))*fraction+"%";gap.style.width=space*fraction+"%";
            band.append(gap);
          }
        }
        lane.append(band);
        for (const o of points.filter(within)) {
          const mark=btn("",()=>go(o),"tr-event"+(o===event?" here":""),null,"event:"+task.id+":"+o.time);
          mark.ariaLabel=mark.title=eventLabel(o);mark.style.left=pos(o.time)+"%";lane.append(mark);
        }
      } else lane.append(text("tr-quiet",points.length?"No events in this window":"No recorded times"));
      if (event) {const line=box("tr-cursor");line.style.left=pos(event.time)+"%";lane.append(line);}
      const pick=title(task,()=>ui.select(task),"tr-task",box("tr-name",text("tr-num",String(i+1).padStart(2,"0")),
        ui.symbol(task),box("tr-label",text("",task.title,"strong"),text("tr-provider",ui.providerName(task)+" · "+ui.names[ui.phase(task)]))));
      const row=item(task,"tr-row"+(task===t?" tr-on":""),pick,lane);
      row.dataset.color=profile.options.color;
      return row;
    });
    paint(v.timeline,head,...(rows.length?rows:[text("tr-quiet tr-empty",ui.filter==="done"?"Done tasks are hidden in Current sessions.":"No current sessions")]));
    const solo=btn(view.solo?"All sessions":"Show selected only",()=>ui.set({solo:!view.solo}),"",icon("filter"),"tr-solo");
    const list=box("tr-entries",...visible.slice().reverse().map(o=>{
      const b=ui.tint(btn("",()=>go(o),"tr-log-event",null,"log:"+o.task.id+":"+o.time),o.task);
      b.title=eventLabel(o);b.setAttribute("aria-pressed",String(event===o));
      b.append(text("tr-time",fmt(o.time)),text("ws-dot",""),text("tr-what",o.word),text("tr-who",o.task.title));return b;
    }));
    paint(v.log,box("tr-top",text("","Event log","h2"),solo),visible.length?list:text("tr-quiet","No recorded events"));
    if (event!==undefined && t && (v.last!==event.time || v.lastId!==t.id)) {
      v.last=event.time;v.lastId=t.id;
      const hit=list.querySelector('[aria-pressed="true"]');
      const lineHeight=hit?.offsetHeight || 1;
      ui.scroll(v.log,hit ? Math.max(0,Math.round((hit.offsetTop-v.log.clientHeight/2)/lineHeight)*lineHeight):0);
    }
    const details=t ? box("tr-read",box("ws-overline",ui.status(t),ui.provider(t)),text("",t.title,"h2"),
      event ? text("tr-fact",date(event.time)+" · "+event.word,"p"):null,
      text("tr-brief",ui.brief(t),"p"),BoardAgents.strip(t),ui.actions(t,{more:true}))
      : box("tr-read",text("","No current sessions","h2"),
        text("tr-brief",ui.filter==="done"?"Done tasks are hidden while Current sessions is selected.":"All matching tasks are in Done.","p"),
        box("ws-actions",btn("Fit all",()=>ui.set({window:0,event:null}),"",icon("filter"),"tr-fit-all")));
    paint(v.summary,details);
  },
});
