// 独立子文档吃掉整段指针手势；绝不短暂隐藏输入层来做命中测试。
function startPicker(round) {
  const layer = document.createElement('iframe');
  layer.popover = 'manual';
  layer.style.cssText = 'all:initial!important;position:fixed!important;inset:0!important;width:100vw!important;height:100vh!important;border:0!important;padding:0!important;margin:0!important;background:transparent!important;pointer-events:auto!important;color-scheme:normal!important';
  const ctrl = new AbortController(), { signal } = ctrl;
  const selected = new Set(), pointers = new Set();
  const roots = new Set(), underlying = new WeakSet();
  const topLayer = ':popover-open,:modal,:fullscreen';
  const ttl = 4500;
  let deadline = Date.now()+ttl, alive=true, result=null, pending=false, timer, observer, child;
  function finish(done=false, failed=false) {
    if (!alive) return;
    if (pointers.size && layer.isConnected && layer.contentDocument === child) {
      pending=true;
      return;
    }
    alive=false;
    ctrl.abort();observer?.disconnect();roots.clear();clearInterval(timer);layer.remove();
    result = {type:failed?'unsupported':'picked',round,items:[]};
    if (done) result.items=Array.from(selected,describe);
    selected.clear();
  }
  // showPopover 不需要改动 DOM。必须在它进入顶层前停止，不能等下一次指针事件判断。
  function beforeToggle(e) {
    if (e.target !== layer && e.newState === 'open' && e.target.matches('[popover],dialog')) finish(false,true);
  }
  function intact() {
    for (const root of roots) {
      for (const el of root.querySelectorAll(topLayer)) {
        if (el !== layer && !underlying.has(el)) return false;
      }
    }
    return true;
  }
  function covered() {
    if (!layer.isConnected || layer.contentDocument!==child || !layer.matches(':popover-open') || document.pointerLockElement) return false;
    const rect=layer.getBoundingClientRect();
    return rect.x===0 && rect.y===0 && rect.width>=document.documentElement.clientWidth && rect.height>=document.documentElement.clientHeight &&
      [[1,1],[innerWidth/2,innerHeight/2],[document.documentElement.clientWidth-2,document.documentElement.clientHeight-2]].every(([x,y])=>document.elementFromPoint(x,y)===layer);
  }
  function check(checkTop=true) {
    if (alive && (pending || Date.now()>=deadline || !covered() || (checkTop && !intact()))) finish(false,true);
    return alive && !pending;
  }
  try {
    requireState(!document.pointerLockElement && !document.querySelector(':active') && layer.showPopover);
    // beforetoggle 不跨影子边界。初始和后挂载的开放影子树分别监听，检查新子树时包含宿主自身。
    function scan(node) {
      const elements = document.createNodeIterator(node, NodeFilter.SHOW_ELEMENT);
      for (let el = elements.nextNode(); el; el = elements.nextNode()) {
        if (el.hasPointerCapture(1) || (el.shadowRoot && !watch(el.shadowRoot))) return false;
      }
      return true;
    }
    function watch(root) {
      if (roots.has(root)) return true;
      roots.add(root);
      const target = root === document ? window : root;
      target.addEventListener('beforetoggle',beforeToggle,{signal,capture:true});
      target.addEventListener('fullscreenchange',()=>finish(false,true),{signal,capture:true});
      observer.observe(root,{childList:true,subtree:true});
      return scan(root);
    }
    observer=new MutationObserver(records=>{
      const count=roots.size;
      let changed=false;
      for (const {target,addedNodes} of records) {
        if (target===layer || target===document.documentElement) changed=true;
        for (const node of addedNodes) {
          if (node.nodeType===Node.ELEMENT_NODE && node.isConnected && !scan(node)) return finish(false,true);
        }
      }
      // 新挂载的影子树可能在同一任务内已经打开了局部浮层。
      if (changed || roots.size!==count || !layer.isConnected) check();
    });
    requireState(watch(document));
    for (const root of roots) {
      for (const el of root.querySelectorAll(topLayer)) underlying.add(el);
    }
    document.documentElement.append(layer);layer.showPopover();
    child=layer.contentDocument;
    requireState(child?.body && covered());
    child.body.style.cssText='margin:0;background:transparent;cursor:crosshair;touch-action:none;user-select:none;height:100vh';
    const add=(tag,css,parent=child.body)=>{
      const node=child.createElement(tag);node.style.cssText=css;parent.append(node);return node;
    };
    const bar=add('div','position:fixed;top:12px;right:12px;display:flex;gap:8px;border-radius:12px;background:#262626;color:white;padding:8px;font:14px system-ui;align-items:center;z-index:1');
    const status=add('span','',bar), done=add('button','cursor:pointer;padding:6px',bar), cancel=add('button','cursor:pointer;padding:6px',bar);
    const zh=navigator.language.startsWith('zh');
    done.textContent=zh?'完成':'Done';cancel.textContent=zh?'取消':'Cancel';
    const marks=add('div','pointer-events:none');
    function render(hover) {
      marks.replaceChildren();status.textContent=`${selected.size} · Esc`;
      let n=0;
      for (const el of new Set([...selected,hover])) {
        if (!el) continue;
        const {left,top,width,height}=el.getBoundingClientRect();
        const mark=add('div',`position:fixed;left:${left}px;top:${top}px;width:${width}px;height:${height}px;outline:2px solid #367df2;background:#367df221`,marks);
        if(selected.has(el)) add('span','background:#367df2;color:white;font:14px system-ui;padding:2px',mark).textContent=String(++n);
      }
    }
    function hit(e) {
      if (bar.contains(e.target)) return;
      const rect=layer.getBoundingClientRect();
      const x=rect.x+e.clientX*rect.width/child.defaultView.innerWidth,y=rect.y+e.clientY*rect.height/child.defaultView.innerHeight;
      const stack=document.elementsFromPoint(x,y);
      if(stack[0]!==layer) {finish(false,true);return;}
      const el=stack.find(el=>el!==layer);
      if (!el || el===document.documentElement || el===document.body) return;
      if (el.matches('iframe,frame,object,embed')) {status.textContent=zh?'不支持此框架，请截图':'Unsupported frame — use screenshot';return;}
      return el.closest('button,a,input,textarea,select,[role]')||el;
    }
    const listen=(type,fn)=>child.addEventListener(type,e=>{if(e.isTrusted)fn(e);},{signal,capture:true});
    listen('pointerdown',e=>{
      pointers.add(e.pointerId);
      if (!check()) return;
      try { e.target.setPointerCapture(e.pointerId); } catch { finish(false,true); }
    });
    for (const kind of ['pointerup','pointercancel','lostpointercapture']) listen(kind,e=>{
      pointers.delete(e.pointerId);
      if(pending)setTimeout(check,0);
    });
    listen('pointermove',e=>{if(check(false))render(hit(e));});
    listen('click',e=>{
      if(!check())return;
      if(e.target===done || e.target===cancel){finish(e.target===done);return;}
      const el=hit(e);if(!el)return;
      if(!selected.delete(el) && selected.size<12)selected.add(el);
      render();
    });
    listen('keydown',e=>{if(e.key==='Escape')finish();});
    window.addEventListener('pagehide',()=>{pointers.clear();finish();},{signal});
    for(const kind of ['visibilitychange','resume']) document.addEventListener(kind,check,{signal});
    observer.observe(layer,{attributes:true});
    timer=setInterval(check,200);render();layer.focus({preventScroll:true});
    requireState(check());
    return {get active(){return alive;},cancel:()=>finish(),poll(id){requireState(id===round);if(check())deadline=Date.now()+ttl;return result;}};
  } catch(error) {finish(false,true);throw error;}
}
