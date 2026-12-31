// 永远只在主帧的独立 world 中执行。引用不跨文档，不按名称重新解析。
const refs = new Map(), ids = new WeakMap(), bound = document, site = location.origin;
let picker;
const clean = text => String(text || '').replace(/\?\S+|[\w-]{36,}/g, '…').replace(/\s+/g, ' ').trim();
function requireState(ok) { if (!ok) throw Error('expired'); }
function describe(el) {
  let ref = ids.get(el);
  if (!ref) {
    ref = 'p' + Array.from(crypto.getRandomValues(new Uint32Array(4)), n=>n.toString(16).padStart(8,'0')).join('');
    ids.set(el,ref);
    refs.set(ref,new WeakRef(el));
  }
  const name = clean(el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('title') || (el.matches('input,textarea') ? '' : el.innerText)).slice(0,100);
  const role = clean(el.getAttribute('role') || el.localName).slice(0,40);
  return {ref,...inspectElement(el,role,name,'',`page.ref("${ref}")`)};
}
function resolve(id) {
  const el = refs.get(id)?.deref();
  requireState(el?.isConnected && el.ownerDocument === bound && el.getRootNode() === bound);
  return el;
}
function visible(el) {
  const r = el.getBoundingClientRect();
  return r.width > 0 && r.height > 0 && el.checkVisibility({opacityProperty:true,visibilityProperty:true});
}
function enabled(el) {return !el.matches(':disabled') && !el.closest('[inert],[aria-disabled="true"]');}
function act(op,el,value) {
  requireState(!picker?.active && el instanceof HTMLElement && visible(el) && enabled(el));
  const r = el.getBoundingClientRect();
  const hit = document.elementFromPoint(r.left+r.width/2,r.top+r.height/2);
  requireState(hit && el.contains(hit));
  if (op === 'click') {
    const link = el.closest('a[href],area[href]');
    requireState(!el.closest('input[type=file],label,[download]') && (!link || ['https:', 'http:'].includes(link.protocol)));
    if (el.matches('button,input[type=submit],input[type=image]') && el.form) {
      requireState(['https:', 'http:'].includes(new URL(el.getAttribute('formaction') || el.form.action, document.baseURI).protocol));
    }
    HTMLElement.prototype.click.call(el);
  } else {
    const input = el instanceof HTMLInputElement;
    requireState(!el.readOnly && (input ? ['text','search','email','url','tel','number'].includes(el.type) : el instanceof HTMLTextAreaElement));
    if (op === 'focus') HTMLElement.prototype.focus.call(el,{preventScroll:true});
    else {
      requireState(document.activeElement === el);
      if (op === 'set') Object.getOwnPropertyDescriptor(input ? HTMLInputElement.prototype : HTMLTextAreaElement.prototype,'value').set.call(el,value);
      else el.dispatchEvent(new Event(op,{bubbles:true}));
    }
  }
  return true;
}
globalThis.__borrow = (op,args) => {
  if (op === 'stop') {picker?.cancel();refs.clear();delete globalThis.__borrow;return true;}
  requireState(document === bound && window === top && location.origin === site);
  const el = args.ref ? resolve(args.ref) : null;
  switch(op) {
    case 'pick': requireState(!picker?.active); picker = startPicker(args.round);return true;
    case 'poll': {
      const result = picker.poll(args.round);
      if (result) picker = undefined;
      return result;
    }
    case 'validate': args.refs.forEach(resolve);return true;
    case 'title': return clean(document.title);
    case 'url': return location.origin + location.pathname;
    case 'snapshot': {
      const root = el || document.body;
      const items = Array.from(root.querySelectorAll('a,button,input,textarea,select,[role],[tabindex]')).filter(visible).slice(0,500).map(describe);
      return {title:clean(document.title),text:clean(root.innerText).slice(0,80000),items};
    }
    case 'innerText': case 'textContent': return clean(el.innerText);
    case 'boundingBox': return describe(el).rect;
    case 'isVisible': return visible(el);
    case 'isEnabled': return enabled(el);
    case 'clip': {
      requireState(!picker?.active);
      if (!el) {
        if (!args.full) return null;
        const {scrollWidth:width,scrollHeight:height}=document.documentElement;
        requireState(width*height*devicePixelRatio**2 <= 64000000);
        return {x:0,y:0,width,height,scale:1};
      }
      requireState(visible(el) && !el.matches('input[type=password]'));
      const r=el.getBoundingClientRect(), x=Math.max(0,r.left), y=Math.max(0,r.top);
      const width=Math.min(innerWidth,r.right)-x,height=Math.min(innerHeight,r.bottom)-y;
      requireState(width>0 && height>0);
      return {x:x+scrollX,y:y+scrollY,width,height,scale:1};
    }
    case 'click': case 'focus': case 'set': case 'input': case 'change': return act(op,el,args.value);
    default: throw Error('unsupported');
  }
};
return true;
