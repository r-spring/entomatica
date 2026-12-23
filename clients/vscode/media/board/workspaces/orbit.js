// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/workspaces/orbit.js
// Changed: nothing but this note.
// Orbit uses a polar layout. Only actual parent IDs produce links between tasks.
Entomatica.register({
  id:"orbit", name:"Orbit", description:"Inspect a task and follow its parent or subtasks.",
  mark:"M19 8a8 8 0 1 1-3-3 M22 5a3 3 0 1 1-6 0 3 3 0 0 1 6 0 M15 12a3 3 0 1 1-6 0 3 3 0 0 1 6 0",
  colors:{background:"#0b0e20",surface:"#141830",ink:"#f4f6ff",muted:"#aab4d1",button:"#0c1022",accent:"#a7a2ff",
    "needs-input":"#ffb852",review:"#4ae5b6",running:"#55ceff",queued:"#c49cff",done:"#a1adb9",
    claude:"#ff9e74",codex:"#73caff",grok:"#62e7bb",antigravity:"#dfa2ff"},
  options:{
    labels:{label:"Satellite labels",values:["provider","status","model"]},
    stars:{label:"Star field",values:["on","off"]},size:{label:"Orbit size",values:["eight","six","four"]},
  },
  mount(ui,root) {
    const {svg,box,region,h}=ui;
    const sky=svg("svg",{class:"orb-sky",viewBox:"0 0 1000 760",preserveAspectRatio:"none","aria-hidden":true});
    // Fixed positions prevent twinkling on host activity.
    if (ui.profile.options.stars==="on") for(let i=1;i<=247;i++) {
      sky.append(svg("circle",{cx:(i*1061.3343)%998,cy:(i*i*243.231)%760,r:i%11===0?1.55:.83,fill:"currentColor",opacity:(i%5+1)*.108}));
    }
    const grid=svg("svg",{class:"orb-grid",viewBox:"0 0 1000 760",preserveAspectRatio:"none","aria-hidden":true});
    for(const r of [104,169,260,327,430]) grid.append(svg("ellipse",{cx:500,cy:380,rx:r*1.27,ry:r,
      "vector-effect":"non-scaling-stroke",class:r===260?"orb-path":r===169?"orb-guide":"orb-ring"}));
    const links=svg("svg",{class:"orb-links",viewBox:"0 0 1000 760",preserveAspectRatio:"none","aria-hidden":true});
    const toolbar=box("orb-toolbar"),nodes=box("orb-nodes"),center=box("orb-center"),pages=box("orb-pages");
    const field=box("orb-field",grid,links,center,nodes);
    const list=region("orb-list","orbit-list"), aside=region("orb-inspector","orbit-info");
    const map=box("orb-map",sky,toolbar,field,list,pages);
    root.append(box("orb-work",map,aside));
    return {nodes,center,toolbar,pages,field,list,links,aside};
  },
  render(ui,v) {
    const {box,btn,icon,text,tool,item,title,status,provider,phase,tint,profile,view,svg,paint,selected:t}=ui;
    const family=ui.tasks.find(a=>a.id===view.family);
    const ids=new Set(family ? [family.id] : []);
    if (family) {
      const byParent = new Map();
      for(const a of ui.tasks) {
        if(!byParent.has(a.parentId))byParent.set(a.parentId,[]);
        byParent.get(a.parentId).push(a.id);
      }
      for(const id of ids)for(const child of byParent.get(id)||[])ids.add(child);
    }
    const inFamily=family && ids.has(t.id);
    const tasks=inFamily ? ui.tasks.filter(a=>ids.has(a.id)) : ui.tasks;
    ui.scope(tasks,t);
    const list=!!view.list;
    const count=Math.min(ui.narrow?4:8,{four:4,six:6,eight:8}[profile.options.size]);
    const ordinal=tasks.indexOf(t), page=Math.floor(ordinal/count), start=page*count;
    const shown=tasks.slice(start,start+count), total=Math.ceil(tasks.length/count);
    const toggle=(label,value,glyph)=>{
      const b=btn(label,()=>ui.set({list:value}),"orb-toggle",icon(glyph),"orbit:"+label);
      b.setAttribute("aria-pressed",String(value===list));return b;
    };
    paint(v.toolbar,box("orb-caption",text("","Task map","h1"),inFamily?btn("Show all",()=>ui.set({family:null}),"",icon("left")):null),
      box("orb-switch",toggle("Map",false,"goal"),toggle("List",true,"sort")));
    v.list.hidden=!list;v.field.hidden=list;v.pages.hidden=list;
    if(list) {
      paint(v.list,...tasks.map(a=>item(a,"orb-row"+(a===t?" selected":""),status(a),title(a,()=>ui.select(a)),provider(a),ui.age(a.updatedAt,"short"))));
    } else {
      const position=new Map();
      const points=shown.map((a,i)=>{
        const angle=i*Math.PI*2/shown.length-Math.PI/2;
        const x=500+Math.cos(angle)*330, y=380+Math.sin(angle)*260;
        position.set(a.id,{x,y});
        const glyph=ui.symbol(a);
        const name=profile.options.labels==="provider"?ui.providerName(a):profile.options.labels==="model"?ui.modelName(a)||ui.providerName(a):ui.names[phase(a)];
        const label=box("orb-label",text("orb-title",a.title),text("orb-sub",name));
        const b=title(a,()=>ui.select(a),"orb-pick",box("orb-target",box("orb-planet",glyph),label));
        b.setAttribute("aria-pressed",String(t===a));
        const node=item(a,"orb-node"+(t===a?" selected":""),b);
        node.style.left=x/10+"%";node.style.top=y/7.6+"%";
        return node;
      });
      paint(v.nodes,...points);
      const curves=[];
      for (const a of shown) {
        const from=position.get(a.parentId),to=position.get(a.id);
        if (!from) continue;
        const mx=(from.x+to.x)/2,my=(from.y+to.y)/2;
        const bend=Math.hypot(mx-500,my-380)<109?-.65:.32;
        const cx=mx+(mx-500)*bend-(to.y-from.y)*(bend<0?.46:0),cy=my+(my-380)*bend+(to.x-from.x)*(bend<0?.46:0);
        curves.push(svg("path",{d:"M"+from.x+" "+from.y+" Q"+cx+" "+cy+" "+to.x+" "+to.y,
          class:"orb-link"+(a.id===t.id||a.parentId===t.id?" on":""),"vector-effect":"non-scaling-stroke"}));
      }
      paint(v.links,...curves);
      const dial=svg("svg",{viewBox:"0 0 130 130","aria-hidden":"true"});
      let offset=0;
      for (const k of profile.order) {
        const part=tasks.filter(a=>phase(a)===k).length*100/tasks.length;
        if(!part)continue;
        dial.append(svg("circle",{cx:65,cy:65,r:56,pathLength:100,fill:"none",stroke:"var(--w-"+k+")","stroke-width":4,
          "stroke-dasharray":Math.max(.12,part-.95)+" 100","stroke-dashoffset":-offset,transform:"rotate(-90 65 65)"}));
        offset+=part;
      }
      paint(v.center,dial,box("orb-total",text("",tasks.length,"strong"),text("",tasks.length===1?"task":"tasks")));
      const move=step=>ui.select(tasks[(ordinal+step+tasks.length)%tasks.length]);
      const jump=step=>ui.select(tasks[((page+step+total)%total)*count]);
      paint(v.pages,curves.length?box("orb-key",text("orb-sample",""),"Parent and subtask"):null,
        total>1?box("orb-page",tool("Previous page",icon("left"),()=>jump(-1)),text("",(page+1)+" / "+total),tool("Next page",icon("right"),()=>jump(1))):null,
        tasks.length>1?box("orb-page",tool("Previous task",icon("cl"),()=>move(-1),"orb-prev"),text("",(ordinal+1)+" of "+tasks.length),tool("Next task",icon("right"),()=>move(1),"orb-next")):null);
    }
    const parent=ui.parent(t),children=ui.children(t);
    const related=[parent,...children].filter(Boolean);
    const choose=a=>ui.tasks.includes(a)?ui.select(a):ui.open(a);
    const info=ui.info(t);
    const connection=related.length ? box("orb-related",
      box("orb-related-title",text("","Connected tasks","h3"),
        tasks.length<ui.tasks.length || !ui.tasks.includes(parent||t)? null:
          btn("Show family",()=>ui.set({family:(parent||t).id}),"",icon("branch"))),
      ...related.map(a=>tint(btn("",()=>choose(a),"orb-relative",box("orb-kin",ui.symbol(a),
        box("",text("",a===parent?"Parent task":"Subtask"),text("",a.title,"strong")),icon("right")),"relative:"+a.id),a))) : null;
    paint(v.aside,info,connection);
    if(v.lastId!==t.id) {ui.scroll(v.aside); v.lastId=t.id;}
  },
});
