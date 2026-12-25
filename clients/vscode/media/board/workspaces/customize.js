// Carried over from Robert's own Entomatical board (the reference snapshot in this repository, imported from
// Entomatical's development/entomatica at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by its LICENSE file):
//   media/board/workspaces/customize.js
// Changed: the header stands at the top or the bottom, with no tabs at a side, and the order and Restore defaults, changed by buttons, keep a click
// outside the dialog from closing it (core.js, holdDialog).
// A portable recipe customizes a registered workspace. A recipe is data, never evaluated source.
const WorkspaceEditor = (() => {
  const sources=new Map();
  let currentSource;
  function receive({workspace,files}) {
    if (files) sources.set(workspace,files);
    if (currentSource?.id===workspace) currentSource.show(files);
  }
  const statuses=["needs-input","review","running","queued","done"];
  const choices={
    font:["system","serif","mono"],density:["compact","regular","roomy"],navigation:["top","bottom","left","right"],
    inspector:["right","left","wide"],composer:["center","right","bottom"],sort:["board","title","recent"],
  };
  const base = d => ({
    version:1,base:d.id,name:d.name,colors:{...d.colors},textSize:15,font:"system",density:"regular",
    navigation:"top",inspector:"right",composer:"center",sort:"board",
    order:[...statuses],toolbar:["search","customize","create","tools"],
    keys:{previous:"[",next:"]",search:"/",open:"o",create:"n",customize:"c"},
    options:Object.fromEntries(Object.entries(d.options || {}).map(([key,o])=>[key,o.values[0]])),
    ...structuredClone(d.defaults || {}),
  });
  function exact(actual,keys,label) {
    if (!Array.isArray(actual) || actual.length!==keys.length || keys.some(k=>!actual.includes(k))) throw Error(label+" needs one of each of "+keys.join(", ")+".");
  }
  function validate(d,p) {
    const expected=base(d);
    if (!p || p.base!==d.id || p.version!==1) throw Error("Use a version 1 recipe for "+d.name+".");
    exact(Object.keys(p),Object.keys(expected),"Theme recipe");
    if (typeof p.name!=="string" || !p.name.trim() || p.name.length>20) throw Error("Use a theme name of 1 to 20 characters.");
    if (!Number.isInteger(p.textSize) || p.textSize<13 || p.textSize>21) throw Error("Text size must be between 13 and 21.");
    for (const [k,values] of Object.entries(choices)) if (!values.includes(p[k])) throw Error(k+" must be one of "+values.join(", ")+".");
    for (const key of ["colors","keys","options"]) exact(Object.keys(p[key] || {}),Object.keys(expected[key]),key);
    for (const key of ["order","toolbar"]) exact(p[key],expected[key],key);
    for (const [k,v] of Object.entries(p.colors)) if (typeof v!=="string" || !/^#[0-9a-f]{6}$/i.test(v)) throw Error(k+" needs a color like #21d4c5.");
    for (const [k,v] of Object.entries(p.options)) if (!d.options[k].values.includes(v)) throw Error("Check the value of "+k+".");
    const keys=Object.values(p.keys);
    if (new Set(keys).size!==keys.length || keys.some(v=>typeof v!=="string" || !/^[a-z,./;[\]\-=]$/.test(v) || "jkp".includes(v)))
      throw Error("Choose different lowercase keys or punctuation. J, K and P are reserved.");
    return p;
  }
  function resolve(d,p) {
    // The header was once tabs that could stand at a side. A recipe that says so still reads, with the header on top.
    if (p) try {const r=validate(d,structuredClone(p));if (r.navigation!=="bottom") r.navigation="top";return r;} catch { /* incompatible stored recipe after a version change */ }
    return base(d);
  }
  const display = s=>s[0].toUpperCase()+s.slice(1);
  function open(ui) {
    const {box,text,btn,tool,icon,h,def,root}=ui;
    const dlg=h("dialog",{className:"vs ws-dialog ws-editor",ariaLabel:"Customize workspace"});
    let draft=structuredClone(ui.profile), tab="edit", applied=false;
    const toolbar=box("ws-edit-tabs"), body=box("ws-edit-body"), note=h("div",{role:"alert",className:"ws-error",hidden:true});
    const json=h("textarea",{className:"ws-json",spellcheck:false,ariaLabel:"Theme JSON",wrap:"off"});
    const status=h("span",{role:"status"});
    const fail=e=>{note.hidden=false;note.textContent=e.message;};
    function sample(p) {
      for (const [k,v] of Object.entries(p.colors)) root.style.setProperty("--w-"+k,v);
      root.style.setProperty("--w-size",p.textSize+"px");
    }
    const label=(word,control)=>h("label",{},text("",word),control);
    function select(word,key,items,target=draft) {
      const input=h("select",{ariaLabel:word},...items.map(v=>h("option",{value:v,textContent:display(v),selected:target[key]===v})));
      input.onchange=()=>{target[key]=input.value;};return label(word,input);
    }
    function read() {
      try { if (tab==="code") draft=validate(def,JSON.parse(json.value)); note.hidden=true;return true; }
      catch(e) {fail(e);return false;}
    }
    const showTab=next=>{
      if (!read()) return;
      tab=next;draw();
      toolbar.querySelector('[aria-pressed="true"]')?.focus();
    };
    function copy(value) {
      if (typeof window.entomaticaSampleCopy==="function") window.entomaticaSampleCopy(value,status);
      else {send("copyText",{text:value});setText(status,"Copy requested");}
    }

    function showSources() {
      const show=files=>{
        if (tab!=="source" || !files) {
          if (!files && tab==="source") body.replaceChildren(text("","Source files unavailable.","p"));
          return;
        }
        const selector=h("select",{ariaLabel:"Theme source"},...Object.keys(files).map(k=>h("option",{textContent:k})));
        const code=h("textarea",{className:"ws-json",readOnly:true,ariaLabel:"Source",wrap:"off"});
        selector.onchange=()=>{code.value=files[selector.value]||"";code.scrollTop=code.scrollLeft=0;};
        selector.onchange();
        const guide=btn("Author guide",()=>{selector.value="Author guide";selector.onchange();code.focus();});
        body.replaceChildren(box("ws-tools-title",selector,guide,btn("Copy",()=>copy(code.value))),code);
      };
      const files=sources.get(def.id);
      if (files) return show(files);
      currentSource={id:def.id,show};
      body.replaceChildren(text("","Loading source files…","p"));
      send("workspaceSources",{workspace:def.id});
    }
    function orderControls(title,items,names) {
      const group=box("ws-order");
      function list() {
        group.replaceChildren(...items.map((key,i)=>{
          const word=names[key] || display(key);
          function move(direction) {
            const target=i+direction;
            items.splice(i,1);items.splice(target,0,key);
            holdDialog(dlg);list();
            const buttons=group.children[target].querySelectorAll("button");
            const preferred=buttons[direction<0?0:1];
            (preferred.disabled?buttons[direction<0?1:0]:preferred).focus();
          }
          const earlier=tool("Move earlier"+" · "+word,icon("left"),()=>move(-1));
          const later=tool("Move later"+" · "+word,icon("right"),()=>move(1));
          earlier.disabled=i===0;later.disabled=i===items.length-1;
          return box("ws-order-entry",text("",word),earlier,later);
        }));
      }
      list();
      return box("",text("ws-kicker",title,"h3"),group);
    }
    function draw() {
      toolbar.replaceChildren();
      const tabs=[["edit","Appearance & layout"],["code","Theme JSON"],["controls","Controls"],["source","Source files"]];
      for (const [id,label] of tabs) {
        const b=btn(label,()=>showTab(id));b.setAttribute("aria-pressed",String(id===tab));toolbar.append(b);
      }
      setText(status,"");body.scrollTop=0;
      if (tab==="code") {
        json.value=JSON.stringify(draft,null,2);
        body.replaceChildren(text("","Use the same base workspace. Change colors, controls, order and keyboard shortcuts here.","p"),
          json,btn("Copy theme code",()=>copy(json.value)));
        return;
      }
      if (tab==="source") return showSources();
      if (tab==="controls") {
        const keys=Object.entries(draft.keys).map(([k,value])=>{
          const input=h("input",{type:"text",value,maxLength:1,spellcheck:false,autocapitalize:"off"});
          input.onfocus=()=>input.select();
          input.oninput=()=>{draft.keys[k]=input.value.toLowerCase();};
          return label(display(k),input);
        });
        body.replaceChildren(box("ws-edit-grid",orderControls("Toolbar order",draft.toolbar,{}),orderControls("Status order",draft.order,ui.names)),
          text("ws-kicker","Keyboard shortcuts","h3"),box("ws-edit-grid ws-bindings",...keys));
        return;
      }
      const name=h("input",{type:"text",value:draft.name,maxLength:20,oninput:e=>{draft.name=e.target.value;}});
      const size=h("input",{type:"number",min:13,max:21,value:draft.textSize,oninput:e=>{
        draft.textSize=e.target.valueAsNumber;if (e.target.validity.valid && draft.textSize) sample(draft);
      }});
      const labels={"needs-input":"Needs you",ink:"Text",button:"Button text"};
      const swatches=Object.entries(draft.colors).map(([key,color])=>{
        const input=h("input",{type:"color",value:color,oninput:()=>{draft.colors[key]=input.value;sample(draft);}});
        return label(labels[key] || display(key),input);
      });
      body.replaceChildren(box("ws-edit-grid",label("Theme name",name),label("Text size",size)),
        text("ws-kicker","Colors","h3"),box("ws-swatches",...swatches),
        text("ws-kicker","Layout","h3"),
        box("ws-edit-grid",...Object.entries({font:"Type",density:"Density",navigation:"Header",sort:"Task order",inspector:"Inspector",composer:"Composer"})
          .map(([k,v])=>select(v,k,k==="navigation"?["top","bottom"]:choices[k])),
          ...Object.entries(def.options || {}).map(([k,o])=>select(o.label,k,o.values,draft.options))));
    }
    const close=()=>dlg.close();
    const apply=btn("Apply changes",()=>{
      if (!read()) return;
      try {validate(def,draft);} catch(e){fail(e);return;}
      applied=true;close();Entomatica.updateProfile(def.id,draft);announce("Theme applied");
    },"ws-primary");
    const reset=btn("Restore defaults",()=>{holdDialog(dlg);draft=base(def);note.hidden=true;sample(draft);tab="edit";draw();});
    dlg.append(box("ws-tools-title",text("","Customize "+def.name,"h2"),tool("Close editor",icon("x"),close)),
      toolbar,body,note,box("ws-edit-actions",reset,status,btn("Cancel",close),apply));
    dlg.onclose=()=>{
      if (currentSource?.id===def.id) currentSource=null;
      if (!applied && root.dataset.workspace===def.id) sample(ui.profile);
      dlg.remove();
      if (document.activeElement===document.body) firstShown(".ws-custom, [data-focus-key=ws-tools]")?.focus();
    };
    draw();openDialog(dlg);
  }
  return {open,receive,resolve,validate,base};
})();
