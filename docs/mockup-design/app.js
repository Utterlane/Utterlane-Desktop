(() => {
  'use strict';
  const $ = id => document.getElementById(id);
  const shapes = {
    home:'<path d="m3 10 9-7 9 7v10a1 1 0 0 1-1 1h-5v-7H9v7H4a1 1 0 0 1-1-1z"/>',
    mic:'<rect x="9" y="2" width="6" height="13" rx="3"/><path d="M5 10v2a7 7 0 0 0 14 0v-2M12 19v3m-4 0h8"/>',
    note:'<path d="M5 3h11l3 3v10l-5 5H5zM14 21v-6h5M8 8h7m-7 4h5"/>',
    meeting:'<circle cx="9" cy="8" r="3"/><path d="M3 20v-2a6 6 0 0 1 12 0v2m0-15a3 3 0 0 1 0 6m2 3a5 5 0 0 1 4 5v1"/>',
    lecture:'<path d="m2 9 10-6 10 6-10 6zM6 12v5q6 5 12 0v-5m4-3v7"/>',
    agent:'<path d="m12 3 2.3 6.2L20 12l-5.7 2.8L12 21l-2.3-6.2L4 12l5.7-2.8zM20 2v4m-2-2h4"/>',
    audio:'<path d="M3 10v4m4-8v12m5-16v20m5-16v12m4-8v4"/>',
    history:'<path d="M3 10a9 9 0 1 1 1.4 7M3 4v6h6m3-4v6l4 2"/>',
    statistics:'<path d="M3 3v18h18M8 16v-5m5 5V6m5 10V9"/>',
    arrow:'<path d="M4 12h15m-6-6 6 6-6 6"/>',chevron:'<path d="m9 6 6 6-6 6"/>',
    folder:'<path d="M3 6h6l2 3h10v10H3z"/>',upload:'<path d="M12 16V3m-5 5 5-5 5 5M3 15v5h18v-5"/>',
    clock:'<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>', check:'<path d="m4 13 5 5L20 6"/>',
    play:'<path d="m8 4 11 8-11 8z"/>',stop:'<rect x="5" y="5" width="14" height="14" rx="2" fill="currentColor"/>',
    copy:'<rect x="8" y="8" width="13" height="13" rx="2"/><path d="M16 5V3H3v13h2"/>',
    plus:'<path d="M12 4v16M4 12h16"/>',x:'<path d="m6 6 12 12M6 18 18 6"/>',
    layers:'<path d="m3 7 9-4 9 4-9 4zM3 12l9 4 9-4M3 17l9 4 9-4"/>',
    grip:'<path stroke-width="3.4" stroke-dasharray=".1 5" d="M9 6v13m6-13v13"/>',
    settings:'<path d="M10.5 2h3l.6 2.5 1.8.7 2.2-1.3 2.1 2.1-1.3 2.2.7 1.8 2.4.5v3l-2.4.5-.7 1.8 1.3 2.2-2.1 2.1-2.2-1.3-1.8.7-.6 2.5h-3l-.6-2.5-1.8-.7-2.2 1.3L3.8 18l1.3-2.2-.7-1.8-2.4-.5v-3l2.4-.5.7-1.8L3.8 6l2.1-2.1 2.2 1.3 1.8-.7z"/><circle cx="12" cy="12" r="3.2"/>',
    headphones:'<path d="M4 14v-3a8 8 0 0 1 16 0v3"/><rect x="3" y="12" width="4" height="8" rx="2"/><rect x="17" y="12" width="4" height="8" rx="2"/>',
    search:'<circle cx="10" cy="10" r="6.5"/><path d="m15 15 6 6"/>',monitor:'<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M12 17v3m-5 1h10"/>',
    overlay:'<rect x="2" y="4" width="20" height="15" rx="2"/><rect x="11" y="11" width="8" height="5" rx="1"/>',
    window:'<rect x="2.5" y="4" width="19" height="16" rx="2"/><path d="M3 9h18"/>',
    keyboard:'<rect x="2" y="6" width="20" height="13" rx="2"/><path d="M5 10h1m3 0h1m3 0h1m3 0h1M6 14h1m3 0h7"/>',
    rail:'<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M9 4v16"/>',
    book:'<path d="M12 6q-5-4-10-2v14q6-2 10 2 4-4 10-2V4q-5-2-10 2zm0 0v14"/>',
    shield:'<path d="m12 2 8 3v7q0 6-8 10-8-4-8-10V5z"/><path d="m8 11 3 3 5-5"/>',
    guide:'<circle cx="12" cy="12" r="9"/><path d="m15.8 8.2-2.5 5.1-5.1 2.5 2.5-5.1z"/>'
  };
  const icon = name => `<svg aria-hidden="true" class="ico" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.65" stroke-linecap="round" stroke-linejoin="round">${shapes[name] || shapes.audio}</svg>`;
  const esc = text => String(text ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
  const pages = {
    Home:['home','Your recording workspace.'],
    History:['history','Find a transcript and pick up where you left off.'],
    Imports:['folder','Transcribe files and folders while you keep recording.'],
    Statistics:['statistics','Review usage in this local workspace.'],
    Settings:['settings','Make Utterlane work the way you do.'],
    'Getting started':['guide','Set up the parts of Utterlane you want to use.']
  };
  const modeStyles = {
    Dictation:['mic','#2369b6','#e3efff','Ready to dictate.','Turn speech into text at your cursor.'],
    Notes:['note','#95601b','#fbefd8','Ready to take a note.','Collect spoken ideas in a Markdown note.'],
    Meeting:['meeting','#7852a3','#f0e9fa','Ready for the meeting.','Follow the conversation with speaker-labelled text.'],
    Lecture:['lecture','#207a72','#e0f2ec','Ready to caption.','Read live captions from your computer audio.'],
    Agentic:['agent','#965071','#fae8f0','Ready to dictate.','Agentic currently uses plain dictation. No agent is contacted.'],
    Import:['folder','#476580','#e8eff5','','']
  };
  const mark = mode => {
    const [glyph,tone,tint] = modeStyles[mode] || modeStyles.Import;
    return `<span class="symbol" style="--tone:${tone};--tint:${tint}">${icon(glyph)}</span>`;
  };
  // A static sound landscape, intentionally distinct from a live input meter.
  function landscape() {
    const paths=[];
    for (let z=0;z<44;z++) {
      const t=z/43,points=[];
      for (let x=0;x<=540;x+=4) {
        const u=x/540;
        const amp=12+30*Math.sin(u*Math.PI)**2;
        const y=109+t*85+amp*Math.sin(u*8.5-t*2.9)+17*Math.sin(u*12+t*2.2)-60*Math.exp(-((u-.73+t*.23)**2)/.013);
        points.push(`${x},${y.toFixed(1)}`);
      }
      paths.push(`<polyline points="${points.join(' ')}" fill="none" stroke="url(#soundInk)" stroke-width="${z%6===0?1.35:.85}" opacity="${(.45+.44*Math.sin(t*Math.PI)).toFixed(2)}"/>`);
    }
    return `<svg class="illustration" aria-hidden="true" viewBox="0 0 510 215" preserveAspectRatio="none"><defs><linearGradient id="soundInk"><stop stop-color="#599bd1" stop-opacity="0"/><stop offset=".19" stop-color="#6ea7e5"/><stop offset=".57" stop-color="#85e7ea"/><stop offset="1" stop-color="#7ad8f1"/></linearGradient></defs>${paths.join('')}</svg>`;
  }
  const art=landscape();
  const navItem = name => `<button class="navitem" title="${name}" aria-label="${name}" data-go="${name}">${icon(pages[name][0])}<span>${name}</span></button>`;
  const group = (title,names) => `<div class="navgroup"><p class="groupname">${title}</p>${names.map(navItem).join('')}</div>`;
  $('mainnav').innerHTML=group('Workspace',['Home','History','Imports','Statistics']);
  $('footnav').innerHTML=['Settings','Getting started'].map(navItem).join('');
  $('rail').innerHTML=icon('rail');
  document.querySelector('[data-act=hud]').innerHTML=icon('overlay')+'Show HUD';
  document.querySelector('[data-act=tray]').innerHTML=icon('monitor');
  document.querySelector('[data-act=close]').innerHTML=icon('x');
  const settings = $('settings-dialog');
  const settingsEntry = $('footnav').querySelector('[data-go="Settings"]');
  settingsEntry.setAttribute('aria-haspopup','dialog');
  settingsEntry.setAttribute('aria-controls',settings.id);
  $('settings-close').innerHTML=icon('x');
  const sections = { General:'settings', Hotkeys:'keyboard', 'Floating controls':'overlay', 'Recording reminders':'clock', 'Capture modes':'audio', Models:'layers', Vocabulary:'book', 'Audio routes':'headphones', Engine:'monitor', 'Storage & privacy':'shield' };
  $('settings-nav').innerHTML = Object.entries(sections).map(([name,glyph]) => `<button class="settings-section" data-settings-section="${esc(name)}">${icon(glyph)}${esc(name)}</button>`).join('');
  let settingsSection=null, invoker=null, lastSettingsHTML=null, lastWorkspaceHTML=null;
  let page='Home',toastTimer;
  function dialog(title,html){
    $('modal-title').textContent=title;$('modal-content').innerHTML=html;
    if(!$('modal').open)$('modal').showModal();
    placeFeedback();
  }
  // Inert workspace siblings cannot present an actionable reminder above a native modal.
  function placeFeedback(){
    const host=$('modal').open?$('modal'):settings.open?settings:document.body;
    for(const id of ['toast','recording-reminder'])if($(id).parentNode!==host)host.append($(id));
  }
  $('modal').addEventListener('close',placeFeedback);
  function toast(text){
    $('toast').textContent=text;$('toast').hidden=false;
    clearTimeout(toastTimer);toastTimer=setTimeout(()=>$('toast').hidden=true,3200);
  }
  function home(){
    const s=window.studio,p=window.prefs,m=s.mode,style=modeStyles[m];
    const row=r=>`<button class="recordrow" data-record="${esc(r.id)}">${mark(r.mode)}<span class="recordline"><span class="recordname">${esc(r.title)}</span><span class="recordmeta">${r.mode==='Import'?'Import · ':''}${esc(r.text)}</span></span><span class="rowtime">${esc(r.time)}<small>${esc(r.duration)}</small></span>${icon('chevron')}</button>`;
    const setup=(glyph,label,value,where)=>`<button class="setuprow" data-go="${where}">${icon(glyph)}<span><small>${label}</small><b>${esc(value)}</b></span>${icon('chevron')}</button>`;
    const modeButtons=s.modes.map(name=>`<div class="mode-tip-wrap"><button class="modeitem" data-mode="${name}" aria-describedby="tip-${name}" aria-pressed="${m===name}" ${s.live?'disabled':''}>${mark(name)}${name}</button><span class="mode-tip" id="tip-${name}" role="tooltip">${esc(modeStyles[name][4])}</span></div>`).join('');
    return `<section class="capture ${s.live?'live':''}" aria-label="Capture">${art}<div class="capturebody">
      <div class="readiness"><i class="dot"></i>${s.live?'Sample capture active':s.pending?'Finalizing in background':'Ready on this device'}</div>
      <h2>${s.live?'Listening…':style[3]}</h2><p>${s.live||s.pending?esc(s.homeCaption()):style[4]}</p>
      <div class="captureactions"><button class="record" data-act="record">${icon(s.live?'stop':'mic')}${s.live?'Stop recording':'Start recording'}</button><span class="keys" aria-label="${esc(hotkeys.label('record'))}">${hotkeys.keys('record')}</span></div>
      </div></section>
      <section class="modearea"><div class="sectionhead"><h2>Capture mode</h2><button class="linkbtn" data-go="Capture modes">Configure modes ${icon('arrow')}</button></div><div class="modestrip">${modeButtons}</div></section>
      ${window.homeDemo.render()}
      <div class="dashboard"><section class="panel recent"><div class="sectionhead"><h2>Recent transcripts</h2><button class="linkbtn" data-go="History">View history ${icon('arrow')}</button></div>${s.records.filter(r=>r.text).slice(0,4).map(row).join('')||'<p class="muted">No retained transcripts yet.</p>'}</section>
      <section class="panel"><div class="sectionhead"><h2>Recording settings</h2></div><div class="setuplist">${capturePreferences.languageField()}<button class="setuprow" data-go="Audio routes" data-routes-for="${m}">${icon('mic')}<span><small>Audio routes · ${m}</small><b data-route-summary="${m}">${esc(capturePreferences.routeSummary(m))}</b></span>${icon('chevron')}</button>${setup('layers','Speech model',p.model,'Models')}${setup('shield','Processing','Local engine status','Engine')}</div></section></div>
      <p class="homehint">${icon('shield')} Demo audio and sample transcripts. No microphone access required.</p>`;
  }
  const renderers={Home:home,History:()=>studio.renderHistory(),Imports:()=>studio.renderImports(),Statistics:()=>window.usageStats.render()};

  // Background capture and import events share app.paint() with preference changes. Update changed form markup in place so the actual field (and its selection, open dropdown or nested-dialog invoker) survives.
  function updateChildren(parent, next) {
    for (let i = 0; i < next.childNodes.length; i++) {
      const current = parent.childNodes[i], wanted = next.childNodes[i];
      if (!current) {
        parent.append(wanted.cloneNode(true));
        continue;
      }
      if (current.isEqualNode(wanted)) continue;
      if (current.nodeName !== wanted.nodeName) {
        current.replaceWith(wanted.cloneNode(true));
        continue;
      }
      if (current.nodeType !== Node.ELEMENT_NODE) {
        current.nodeValue = wanted.nodeValue;
        continue;
      }
      for (const attr of current.getAttributeNames()) {
        if (!wanted.hasAttribute(attr) && !(attr === 'open' && current.tagName === 'DETAILS')) current.removeAttribute(attr);
      }
      for (const {name, value} of wanted.attributes) {
        if (current.getAttribute(name) !== value) current.setAttribute(name, value);
      }
      updateChildren(current, wanted);
      // Changing a default does not update a dirty textarea or select, e.g. when a guide sample appends to typed practice text.
      if (current.matches('textarea,select,input[value]') && current.value !== wanted.value) current.value = wanted.value;
      if (current.matches('input[type="checkbox"]') && current.checked !== wanted.checked) current.checked = wanted.checked;
    }
    while (parent.childNodes.length > next.childNodes.length) parent.lastChild.remove();
  }
  function patchContent(root, html){
    const template=document.createElement('template');
    template.innerHTML=html;
    updateChildren(root,template.content);
  }
  function paintSettings(){
    const html=prefs.render(settingsSection);
    if(html===lastSettingsHTML)return;
    if(lastSettingsHTML===null)$('settings-content').innerHTML=html;
    else patchContent($('settings-content'),html);
    lastSettingsHTML=html;
  }
  function paint(){
    if(settings.open)paintSettings();
    else document.title=`Utterlane Desktop · ${page}`;
    $('crumb').textContent=page;
    for(const b of document.querySelectorAll('.navitem')){if(b.dataset.go===page)b.setAttribute('aria-current','page');else b.removeAttribute('aria-current')}
    const tools=page==='Home'?`<button class="btn" data-go="Imports">${icon('upload')} Import audio</button>`:'';
    const html=`<div class="pagehead"><div><h1>${page}</h1><p>${pages[page][1]}</p></div>${tools}</div>`+(renderers[page]?renderers[page]():prefs.render(page));
    if(html!==lastWorkspaceHTML){
      if(lastWorkspaceHTML!==null && page==='Getting started')patchContent($('content'),html);
      else $('content').innerHTML=html;
      lastWorkspaceHTML=html;
    }
  }
  const sectionFor = name => name==='Settings'?'General':Object.hasOwn(sections,name)?name:null;
  const hashFor = name => '#'+encodeURIComponent(name);
  function showSection(name, source){
    const opening=!settings.open;
    if(opening)invoker=(source && source!==document.body)?source:(settingsEntry.checkVisibility()?settingsEntry:$('rail'));
    if($('modal').open)$('modal').close();
    if(settingsSection!==name)lastSettingsHTML=null;
    settingsSection=name;
    window.diagnostics?.write('Settings', `Opened ${name}.`);
    $('settings-heading').textContent=name;
    const active=$('settings-nav').querySelector(`[data-settings-section="${CSS.escape(name)}"]`);
    for(const item of $('settings-nav').children){
      if(item===active)item.setAttribute('aria-current','page');else item.removeAttribute('aria-current');
    }
    paintSettings();
    if(opening)settings.showModal();
    placeFeedback();
    document.title=`Utterlane Desktop · Settings · ${name}`;
    $('settings-pane').scrollTop=0;
    if(opening){active.focus();active.scrollIntoView({block:'nearest'})}
    else $('settings-pane').focus({preventScroll:true});
  }
  function openSettings(section='General',source=document.activeElement){
    const name=sectionFor(section);
    if(!name)return;
    const hash=hashFor(name==='General'?'Settings':name);
    if(settings.open)history.replaceState(history.state,'',hash);
    else history.pushState({settingsFrom:page},'',hash);
    showSection(name,source);
  }
  function showWorkspace(name,returnFocus=false){
    if($('modal').open)$('modal').close();
    if(settings.open)settings.close();
    settingsSection=null;lastSettingsHTML=null;
    placeFeedback();
    if(page!==name)lastWorkspaceHTML=null;
    page=name;
    window.diagnostics?.write('Workspace', `Showing ${name}.`);
    if(!returnFocus){
      document.body.classList.remove('drawer');$('desk').hidden=true;document.querySelector('.window').hidden=false;
      window.scrollTo(0,0);updateRail();
    }
    paint();
    let target=$('content');
    if(returnFocus){
      if(invoker?.closest('#studio-hud') && !invoker.checkVisibility())studio.showHUD();
      // A new result can replace the underlying Home setup row while Settings is open.
      if(invoker?.isConnected && invoker.checkVisibility())target=invoker;
      else if(invoker?.dataset.go){
        const candidates=[...$('content').querySelectorAll(`[data-go="${CSS.escape(invoker.dataset.go)}"]`)];
        target=candidates.find(item=>item.className===invoker.className) || candidates[0] || target;
      }
      if(!target.checkVisibility())target=$('desk').querySelector('[data-act=restore]');
    }
    invoker=null;target.focus({preventScroll:true});
  }
  function dismissSettings(){
    if(history.state?.settingsFrom===page){history.back();return}
    // A bookmarked Settings link has no workspace entry to return to.
    history.replaceState(null,'',hashFor(page));
    showWorkspace(page,true);
  }
  function go(name,source){
    if(sectionFor(name)){openSettings(name,source);return}
    if(!Object.hasOwn(pages,name))return;
    if(hashPage()!==name){
      if(settings.open)history.replaceState(null,'',hashFor(name));
      else history.pushState(null,'',hashFor(name));
    }
    showWorkspace(name);
  }
  window.app={go,openSettings,paint,dialog,close:()=>$('modal').close(),toast,icon,esc,mark,get page(){return page},get settingsSection(){return settingsSection}};
  function updateRail(){
    const narrow=matchMedia('(max-width:880px)').matches;
    $('rail').setAttribute('aria-expanded',String(narrow?document.body.classList.contains('drawer'):!document.body.classList.contains('compact')));
    studio.positionHUD();
  }
  $('rail').onclick=()=>{document.body.classList.toggle(matchMedia('(max-width:880px)').matches?'drawer':'compact');updateRail()};
  document.addEventListener('keydown',e=>{if(e.key==='Escape'&&!settings.open&&!$('modal').open&&document.body.classList.contains('drawer')){document.body.classList.remove('drawer');updateRail();$('rail').focus()}});
  matchMedia('(max-width:880px)').addEventListener('change',updateRail);
  document.addEventListener('click',event=>{
    if(!settings.open&&document.body.classList.contains('drawer')&&!event.target.closest('aside,#rail')){
      document.body.classList.remove('drawer');updateRail();
    }
    const b=event.target.closest('[data-go],[data-settings-section],[data-mode],[data-record],[data-act]');
    if(!b)return;
    if(b.dataset.settingsSection){openSettings(b.dataset.settingsSection,b);return}
    if(b.dataset.go){go(b.dataset.go,b);updateRail();return}
    if(b.dataset.mode){studio.setMode(b.dataset.mode);paint();return}
    if(b.dataset.record){studio.openRecord(b.dataset.record);return}
    const action=b.dataset.act;
    if(action==='studio-hud' && settings.contains(b)){
      // An explicit surface switch transfers keyboard focus after the modal releases the HUD.
      settings.addEventListener('close',()=>{
        studio.showHUD();
        $('studio-hud').querySelector('.hud-grip').focus({preventScroll:true});
      },{once:true});
      dismissSettings();
      return;
    }
    if(action.startsWith('studio-'))return studio.handle(action,b);
    if(action.startsWith('pref-'))return prefs.handle(action,b);
    if(action==='hud')studio.showHUD();
    if(action==='tray'){
      window.diagnostics?.write('Workspace','Minimized to the preview tray.');
      document.querySelector('.window').hidden=true;$('desk').hidden=false;studio.positionHUD();
      $('desk').querySelector('[data-act=restore]').focus();
    }
    if(action==='restore'){
      if(!$('desk').hidden)window.diagnostics?.write('Workspace','Restored from the preview tray.');
      $('desk').hidden=true;document.querySelector('.window').hidden=false;studio.positionHUD();
      $('content').focus({preventScroll:true});
    }
    if(action==='record')studio.toggle('home');
    if(action==='close')app.close();
  });
  document.addEventListener('change',e=>{if(e.target.dataset.change)prefs.change(e.target.dataset.change,e.target)});
  $('settings-close').onclick=dismissSettings;
  settings.addEventListener('cancel',e=>{e.preventDefault();dismissSettings()});
  for(const popup of [settings,$('modal')])popup.addEventListener('click',e=>{
    if(e.target!==popup)return;
    const r=popup.getBoundingClientRect();
    if(e.clientX<r.left||e.clientX>r.right||e.clientY<r.top||e.clientY>r.bottom){
      if(popup===settings)dismissSettings();else app.close();
    }
  });
  function hashPage(){try{return decodeURIComponent(location.hash.slice(1))}catch{return ''}}
  function routeHash(){
    const name=hashPage(), section=sectionFor(name);
    if(section){showSection(section);return}
    const destination=Object.hasOwn(pages,name)?name:'Home';
    showWorkspace(destination,settings.open && page===destination);
  }
  window.addEventListener('hashchange',routeHash);
  const initial=hashPage();
  page=Object.hasOwn(pages,history.state?.settingsFrom)?history.state.settingsFrom:'Home';
  if(!sectionFor(initial) && Object.hasOwn(pages,initial))page=initial;
  paint();updateRail();
  if(sectionFor(initial))showSection(sectionFor(initial));
  studio.showHUD(false);
  window.diagnostics?.write('App', 'Workspace initialized.');
})();
