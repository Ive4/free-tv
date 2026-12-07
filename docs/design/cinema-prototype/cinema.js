"use strict";

const films = [
  {id:"tide", title:"潮汐来信", source:"北岸影像", count:8, duration:2530, genre:"剧情", about:"末班列车停靠海岸小站。回乡的旅人沿着一封未寄出的信，寻找记忆中的收件人。"},
  {id:"light", title:"雾中灯塔", source:"北岸影像", count:6, duration:2478, genre:"纪实", about:"雾季来临前，一位守塔人记录下海岸线上最后一轮换班。"},
  {id:"road", title:"长夜归途", source:"远山片库", count:5, duration:2856, genre:"剧情", about:"雨夜的山路上，两名素不相识的乘客共乘一辆返乡的车。"},
  {id:"snow", title:"雪线", source:"远山片库", count:4, duration:2142, genre:"纪实", about:"登山队在雪线之上等待一个短暂的晴天。"},
  {id:"shop", title:"海街夜读", source:"北岸影像", count:1, duration:4860, genre:"剧情", about:"海边书店打烊后，店主为晚归的人留着一盏灯。"}
];
const sources = ["北岸影像","远山片库"];
const navItems = [["home","首页","home"],["search","搜索","search"],["category","分类","grid"],["library","我的片库","library"],["settings","设置","settings"]];
const icons = {
  home:"<path d='m3 10 9-7 9 7v10h-6v-6H9v6H3z'/>",
  search:"<circle cx='10' cy='10' r='6.5'/><path d='m15 15 6 6'/>",
  grid:"<rect x='3' y='3' width='7' height='7' rx='1'/><rect x='14' y='3' width='7' height='7' rx='1'/><rect x='3' y='14' width='7' height='7' rx='1'/><rect x='14' y='14' width='7' height='7' rx='1'/>",
  library:"<path d='M4 4v16m5-16v16m4-16 5 16m1-17 3 16'/>",
  settings:"<path d='M9.67 4.14a2.34 2.34 0 0 1 4.66 0 2.34 2.34 0 0 0 3.32 1.92 2.34 2.34 0 0 1 2.33 4.03 2.34 2.34 0 0 0 0 3.82 2.34 2.34 0 0 1-2.33 4.03 2.34 2.34 0 0 0-3.32 1.92 2.34 2.34 0 0 1-4.66 0 2.34 2.34 0 0 0-3.32-1.92 2.34 2.34 0 0 1-2.33-4.03 2.34 2.34 0 0 0 0-3.82 2.34 2.34 0 0 1 2.33-4.03 2.34 2.34 0 0 0 3.32-1.92Z'/><circle cx='12' cy='12' r='3'/>",
  play:"<path d='m6 3 14 9-14 9z' fill='currentColor' stroke='none'/>",
  pause:"<path d='M8 5v14m8-14v14' stroke-width='4'/>",
  next:"<path d='m9 5 7 7-7 7'/>", back:"<path d='m15 5-7 7 7 7'/>"
};
const icon = name => '<svg class="ico" viewBox="0 0 24 24" aria-hidden="true">'+icons[name]+'</svg>';
const root = document.querySelector("#screen"), dialog = document.querySelector("dialog"), panel = document.querySelector("#panel");
const initial = {enabled:[...sources], homeSources:[...sources], favorites:["light"], autoNext:true, history:{tide:[3,1104],light:[1,725],road:[2,1184]}};
const state = JSON.parse(localStorage.getItem("hghub-cinema-demo-v1") || "null") || initial;
const save = () => localStorage.setItem("hghub-cinema-demo-v1",JSON.stringify(state));
const time = seconds => Math.floor(seconds/60)+":"+String(seconds%60).padStart(2,"0");
const art = film => "assets/"+film.id+".webp";
const position = film => state.history[film.id] || [1,0];
const epLabel = n => "第 "+String(n).padStart(2,"0")+" 集";
const available = () => films.filter(f=>state.enabled.includes(f.source));
const button = (action,label,style="ghost",extra="") => '<button type="button" class="'+style+'" data-action="'+action+'" '+extra+'>'+label+'</button>';
const filters = (options,active,action) => '<div class="filters">'+options.map(s=>button(action,s,"chip",'data-value="'+s+'" aria-pressed="'+(s===active)+'"')).join("")+'</div>';
const img = (film,cls="") => '<img class="'+cls+'" src="'+art(film)+'" alt="">';
let homeIndex=0, film=films[0], scope="全部", genre="全部", library="历史", query="", playing=false, currentPage="", returnPage="home", opener=null, draftSources=[];
function resume(f){
  const [ep,sec]=position(f);
  const enabled = state.enabled.includes(f.source);
  const action = enabled ? "play" : "detail";
  const remaining = sec >= f.duration ? "重新播放" : "剩余 "+Math.ceil((f.duration-sec)/60)+" 分钟";
  const summary = enabled ? (f.count>1 ? epLabel(ep)+" · " : "")+remaining : "片源已停用";
  return '<button class="resume" data-action="'+action+'" data-id="'+f.id+'"><span class="thumbnail">'+img(f)+(enabled?'<span class="resume-play">'+icon("play")+'</span>':'')+'</span><div><strong>'+f.title+'</strong><small>'+summary+'</small><progress aria-label="已看进度" value="'+sec+'" max="'+f.duration+'"></progress></div></button>';
}
function card(f){
  return '<button class="card" data-action="detail" data-id="'+f.id+'">'+img(f)+'<strong>'+f.title+'</strong><small class="caption">'+f.source+' · '+(f.count>1?f.count+" 集":"电影")+'</small></button>';
}
function historyFilms(){return Object.keys(state.history).map(id=>films.find(f=>f.id===id)).filter(Boolean)}
function home(){
  const pool=available().filter(f=>state.homeSources.includes(f.source));
  if(!pool.length)return '<section class="page"><h1>'+(!state.enabled.length?'添加片源后开始观看':'选择首页片源')+'</h1>'+(!state.enabled.length?'<a href="#plugins" class="btn">前往插件中心</a>':button("sources","选择片源","btn"))+'</section>';
  film=pool[homeIndex%pool.length];
  const playLabel = position(film)[1] ? "继续播放" : "播放正片";
  const heroId = 'data-id="'+film.id+'"';
  return '<section class="hero">'+img(film,"still")+'<div class="hero-info"><div class="eyebrow">'+button("sources",film.source,"source-link")+' · '+(film.count>1?"剧集":"电影")+'</div><h1>'+button("detail",film.title,"title-button",heroId)+'</h1><p class="metadata">'+(film.count>1?epLabel(position(film)[0])+' · 共 '+film.count+' 集':time(film.duration))+'</p><div class="actions">'+button("play",icon("play"),"btn play-icon",heroId+' aria-label="'+playLabel+'" title="'+playLabel+'"')+(film.count>1?button("episodes","选集","ghost",heroId):"")+'</div></div>'+(pool.length>1?button("next-film","下一部 "+icon("next"),"plain next"):'')+'</section><section class="audience-section"><div class="section-title"><h2>继续观看</h2></div><div class="resume-grid">'+historyFilms().slice(0,3).map(resume).join("")+'</div></section>';
}
function matches(){
  return available().filter(f=>(scope==="全部"||f.source===scope)&&(!query||[f.title,f.source,f.genre].some(s=>s.includes(query.trim()))));
}
function results(){
  const items=matches();
  return items.length?'<div class="cards">'+items.map(card).join("")+'</div>':'<p class="empty">没有找到匹配的作品。试试片名或其他片源。</p>';
}
function search(){
  return '<section class="page search-page"><div class="search-heading"><h1>搜索</h1><label class="search">'+icon("search")+'<input type="search" aria-label="搜索片名或片源" placeholder="搜索片名或片源" id="query"></label></div><div class="search-workspace"><aside aria-label="搜索范围"><h2>片源</h2>'+filters(["全部",...state.enabled],scope,"scope")+'</aside><div id="results" aria-live="polite">'+results()+'</div></div></section>';
}
function category(){
  const groups=state.enabled.map(s=>[s,available().filter(f=>f.source===s&&(genre==="全部"||f.genre===genre))]).filter(([,items])=>items.length);
  return '<section class="page"><h1>分类</h1>'+filters(["全部","剧情","纪实"],genre,"genre")+groups.map(([s,items])=>'<section class="shelf"><div class="section-title"><h2>'+s+'</h2></div><div class="cards">'+items.map(card).join("")+'</div></section>').join("")+(!groups.length?'<p class="empty">暂无该分类内容。</p>':'')+'</section>';
}
function libraryPage(){
  const items=library==="历史"?historyFilms():films.filter(f=>state.favorites.includes(f.id));
  const history=f=>{const [ep,sec]=position(f);return '<button class="history" data-action="detail" data-id="'+f.id+'"><div><strong>'+f.title+'</strong><small>'+f.source+' · '+(state.enabled.includes(f.source)?epLabel(ep)+' · 看到 '+time(sec):"片源已停用")+'</small><progress max="'+f.duration+'" value="'+sec+'"></progress></div>'+img(f)+'</button>'};
  return '<section class="page reading-page"><h1>我的片库</h1>'+filters(["历史","收藏"],library,"library")+(items.length?(library==="历史"?items.map(history).join(""):'<div class="cards">'+items.map(card).join("")+'</div>'):'<p class="empty">还没有收藏的作品。可在作品详情里收藏。</p>')+'</section>';
}
function plug(){
  return '<section class="page reading-page"><h1>插件中心</h1><div class="list">'+sources.map(s=>'<label class="row"><span><strong>'+s+'</strong><small class="caption">示例内容源 · '+(state.enabled.includes(s)?"已启用":"已停用")+'</small></span><input type="checkbox" data-toggle-source="'+s+'" '+(state.enabled.includes(s)?"checked":"")+' aria-label="启用'+s+'"></label>').join("")+'</div></section>';
}
function settings(){
  return '<section class="page reading-page"><h1>设置</h1><div class="list"><a class="row" href="#plugins"><span>插件中心</span>'+icon("next")+'</a><div class="row"><span>首页片源</span>'+button("sources","选择片源","row-button")+'</div><label class="row"><span>自动播放下一集</span><input id="auto-next" type="checkbox" '+(state.autoNext?"checked":"")+'></label></div></section>';
}
function player(){
  const [ep,sec]=position(film);
  return '<section class="hero player">'+img(film,"still"+(playing?" moving":""))+button("back",icon("back")+"返回","ghost play-head")+'<div class="hero-info"><div class="eyebrow">'+film.source+'</div><h1>'+film.title+'</h1><p class="metadata">'+(film.count>1?epLabel(ep)+' · ':'')+'分镜预览</p><div class="actions">'+button("pause",icon(playing?"pause":"play")+(playing?"暂停":"播放"),"btn")+(film.count>1?button("episodes","选集")+button("next-episode","下一集","ghost",ep>=film.count?"disabled":""):"")+'</div><label class="seek"><input id="seek" type="range" aria-label="播放进度" max="'+film.duration+'" value="'+sec+'"><output>'+time(sec)+' / '+time(film.duration)+'</output></label></div></section>';
}
function render(){
  const previous=currentPage;
  const requested=location.hash.slice(1)||"home";
  currentPage=Object.hasOwn(pages,requested)?requested:"home";
  if(currentPage!=="player"){playing=false;returnPage=currentPage}
  if(dialog.open&&previous!==currentPage)dialog.close();
  document.querySelector("#nav").innerHTML=navItems.map(([id,label,i])=>'<a href="#'+id+'" aria-label="'+label+'" title="'+label+'" '+(id===(currentPage==="plugins"?"settings":currentPage)?'aria-current="page"':'')+'>'+icon(i)+'</a>').join("");
  root.innerHTML=pages[currentPage]();
  if(currentPage==="search")document.querySelector("#query").value=query;
  if(previous!==currentPage){window.scrollTo(0,0);if(previous)root.focus({preventScroll:true})}
}
const pages={home,search,category,library:libraryPage,plugins:plug,settings,player};
function modal(title,html){
  dialog.classList.toggle("episode-panel",title==="选集");
  document.querySelector("#panel-title").textContent=title;panel.innerHTML=html;
  if(!dialog.open){opener=document.activeElement;dialog.showModal();document.querySelector("#close").focus()}
}
function episodes(){
  const [ep,seconds]=position(film);
  const progress = seconds ? " · 看到 "+time(seconds) : "";
  modal("选集",'<p class="muted">'+film.title+' · 共 '+film.count+' 集'+progress+'</p><div class="episode-grid">'+Array.from({length:film.count},(_,i)=>button("episode",String(i+1).padStart(2,"0"),"episode",'aria-label="'+epLabel(i+1)+'" data-value="'+(i+1)+'" aria-pressed="'+(ep===i+1)+'"')).join("")+'</div>');
  panel.querySelector('[aria-pressed="true"]').focus();
}
function detail(){
  const fav=state.favorites.includes(film.id),enabled=state.enabled.includes(film.source);
  modal(film.title,img(film,"poster-wide")+'<p class="muted">'+film.source+' · '+film.genre+' · 共 '+film.count+' 集</p><p style="margin-top:12px">'+film.about+'</p><div class="actions">'+(enabled?button("play",icon("play")+(position(film)[1]?(film.count>1?"继续 "+epLabel(position(film)[0]):"继续播放"):"立即播放"),"btn")+(film.count>1?button("episodes","选集"):""):'<a class="btn" href="#plugins">片源已停用 · 去启用</a>')+button("favorite",fav?"已收藏":"收藏","ghost",'aria-pressed="'+fav+'"')+'</div>');
}
function chooseSources(){
  draftSources=[...state.homeSources];
  modal("选择首页片源",state.enabled.length?state.enabled.map(s=>'<label class="row">'+s+'<input type="checkbox" data-home-source="'+s+'" '+(draftSources.includes(s)?"checked":"")+'></label>').join("")+'<div class="actions">'+button("apply-sources","保存选择","btn")+'</div>':'<a class="btn" href="#plugins">前往插件中心</a>');
}
function start(ep=position(film)[0]){
  const [last,sec]=position(film);
  state.history=Object.fromEntries([[film.id,[ep,ep===last && sec<film.duration?sec:0]],...Object.entries(state.history).filter(([k])=>k!==film.id)]);
  save();if(dialog.open)dialog.close();playing=true;
  if(currentPage!=="player")location.hash="player";else render();
}
function redrawAction(action,value){
  render();
  Array.from(root.querySelectorAll("[data-action]")).find(b=>b.dataset.action===action&&(!value||b.dataset.value===value))?.focus({preventScroll:true});
}
document.addEventListener("click",e=>{
  const el=e.target.closest("[data-action]");if(!el)return;
  const {action,value,id}=el.dataset;if(id)film=films.find(f=>f.id===id);
  switch(action){
    case "detail": detail();break;
    case "episodes": episodes();break;
    case "episode": start(Number(value));break;
    case "play": start();break;
    case "pause": playing=!playing;redrawAction(action);break;
    case "next-film": homeIndex++;redrawAction(action);break;
    case "next-episode": if(position(film)[0]<film.count){start(position(film)[0]+1);root.querySelector('[data-action="episodes"]').focus()}break;
    case "back": location.hash=returnPage;break;
    case "scope": scope=value;redrawAction(action,value);break;
    case "genre": genre=value;redrawAction(action,value);break;
    case "library": library=value;redrawAction(action,value);break;
    case "favorite": state.favorites=state.favorites.includes(film.id)?state.favorites.filter(id=>id!==film.id):[...state.favorites,film.id];save();detail();panel.querySelector('[data-action="favorite"]').focus();break;
    case "sources": chooseSources();break;
    case "apply-sources": state.homeSources=draftSources;homeIndex=0;save();dialog.close();render();break;
  }
});
document.addEventListener("input",e=>{
  if(e.target.id==="query"){query=e.target.value;document.querySelector("#results").innerHTML=results()}
  if(e.target.id==="seek"){state.history[film.id][1]=Number(e.target.value);document.querySelector("output").textContent=time(Number(e.target.value))+" / "+time(film.duration);save()}
});
document.addEventListener("change",e=>{
  const s=e.target.dataset.toggleSource,h=e.target.dataset.homeSource;
  if(s){state.enabled=e.target.checked?[...state.enabled,s]:state.enabled.filter(v=>v!==s);scope="全部";save();render();root.querySelector('[data-toggle-source="'+s+'"]').focus()}
  if(h)draftSources=e.target.checked?[...draftSources,h]:draftSources.filter(v=>v!==h);
  if(e.target.id==="auto-next"){state.autoNext=e.target.checked;save()}
});
document.querySelector("#close").onclick=()=>dialog.close();
dialog.addEventListener("close",()=>{
  if(currentPage==="library"){
    const id=opener?.dataset.id;render();
    const item=id&&root.querySelector('[data-id="'+id+'"]');(item||root).focus();
  }else if(opener?.isConnected)opener.focus({preventScroll:true});
});
window.addEventListener("hashchange",render);
document.addEventListener("keydown",e=>{
  if(dialog.open||e.target.matches("input,select,textarea"))return;
  if(e.key==="/"){e.preventDefault();location.hash="search";setTimeout(()=>document.querySelector("#query")?.focus(),0)}
  if(e.key==="Escape"&&currentPage==="player")location.hash=returnPage;
});
setInterval(()=>{
  if(currentPage!=="player"||!playing||dialog.open)return;
  const progress=state.history[film.id];progress[1]=Math.min(progress[1]+1,film.duration);
  const seek=document.querySelector("#seek");seek.value=progress[1];document.querySelector("output").textContent=time(progress[1])+" / "+time(film.duration);
  if(progress[1]===film.duration){
    if(state.autoNext&&progress[0]<film.count)start(progress[0]+1);
    else{playing=false;save();render()}
  }else if(progress[1]%5===0)save();
},1000);
window.addEventListener("pagehide",save);
const phoneLayout = matchMedia("(width <= 760px) or ((pointer: coarse) and (orientation: landscape) and (width <= 1000px) and (height <= 520px))");
function updatePreviewTitle() {
  document.title = phoneLayout.matches ? "FreeTV · 手机版原型" : "FreeTV · PC 版原型";
}
phoneLayout.addEventListener("change", updatePreviewTitle);
updatePreviewTitle();
render();
