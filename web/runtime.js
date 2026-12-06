// rwb JavaScript runtime: the DOM and window APIs that page scripts see.
//
// Shared by both builds. The native app evaluates it in a fresh V8 isolate
// (one per page, on its own thread); the web build evaluates it inside a
// Worker that lives in an opaque-origin sandboxed iframe. Either way the
// runtime never touches the engine's memory: it keeps its own mirror of the
// DOM and talks to the browser only through `host`:
//
//   host.send(json)          asynchronous message to the browser
//   host.parse(html, ctx)    the engine's HTML fragment parser (JSON tree)
//   host.exec(code, url)     run a classic script in the global scope → '' or error text
//   host.resolve(base, rel)  URL resolution (RFC 3986) → absolute URL or ''
//   host.random(n)           n cryptographically random bytes (array)
//
// The browser treats every message from here as untrusted: page scripts can
// tamper with anything in this realm, so all security decisions (same-origin
// policy, CORS, cookie and storage partitioning, navigation rules, popup
// blocking, resource limits) are enforced on the browser side as well.
(function (host) {
  'use strict';
  const G = globalThis;
  // intrinsics captured before any page script can replace them
  const JSONstringify = JSON.stringify, JSONparse = JSON.parse;
  const ObjectDefine = Object.defineProperty, ObjectKeys = Object.keys, ObjectCreate = Object.create;
  const ArrayIsArray = Array.isArray, ArrayFrom = Array.from;
  const MapC = Map, SetC = Set, WeakMapC = WeakMap, PromiseC = Promise, ProxyC = Proxy;
  const now = () => Date.now();
  const perfOrigin = now();
  const fromCharCode = String.fromCharCode;
  const GEVAL = G.eval; // indirect eval = global scope (developer tools console)

  // ------------------------------------------------------------ messaging
  let pending = []; // mutation records not yet sent
  const MO = []; // MutationObserver registrations
  function flush() {
    if (pending.length) {
      const recs = pending;
      pending = [];
      host.send(JSONstringify({ op: 'mutations', records: recs }));
    }
  }
  function send(msg) {
    flush();
    host.send(JSONstringify(msg));
  }
  function rec(r) {
    pending.push(r);
    if (pending.length > 5000) flush();
  }

  const consoleOut = (level) => (...args) => {
    let s;
    try {
      s = args.map(fmt).join(' ');
    } catch (e) {
      s = '[unprintable]';
    }
    if (s.length > 4000) s = s.slice(0, 4000) + '…';
    send({ op: 'console', level, text: s });
  };
  function fmt(v, depth = 0) {
    if (typeof v === 'string') return depth ? JSONstringify(v) : v;
    if (v instanceof Error) return (v.name || 'Error') + ': ' + v.message + (v.stack && depth === 0 ? '\n' + String(v.stack).split('\n').slice(1, 4).join('\n') : '');
    if (v instanceof Node) return '<' + (v.nodeName || '').toLowerCase() + (v.id ? '#' + v.id : '') + '>';
    if (typeof v === 'function') return 'ƒ ' + (v.name || 'anonymous') + '()';
    if (v && typeof v === 'object' && depth < 2) {
      try {
        if (ArrayIsArray(v)) return '[' + v.slice(0, 50).map((x) => fmt(x, depth + 1)).join(', ') + (v.length > 50 ? ', …' : '') + ']';
        return '{' + ObjectKeys(v).slice(0, 30).map((k) => k + ': ' + fmt(v[k], depth + 1)).join(', ') + '}';
      } catch (e) {
        return '[object]';
      }
    }
    return String(v);
  }
  function reportError(e, where) {
    const msg = e && e.message !== undefined ? (e.name || 'Error') + ': ' + e.message : String(e);
    send({ op: 'error', text: msg + (where ? ' (' + where + ')' : '') });
    try {
      const ev = new ErrorEvent('error', { message: msg, error: e, cancelable: true });
      dispatchWindow(ev);
    } catch (_) {}
  }

  // ------------------------------------------------------------ state
  let docURL = 'about:blank';
  let docTitle = '';
  let referrer = '';
  let viewport = { w: 1024, h: 768, docW: 1024, docH: 768, sx: 0, sy: 0, dark: false, dpr: 1 };
  const rects = new MapC(); // engine id -> [x, y, w, h] in document coordinates
  let nextId = 1; // next engine node id
  const byId = new MapC(); // engine id -> Node
  let activation = 0; // transient user activation expiry (ms)
  let readyState = 'loading';
  let histLen = 1, histState = null;
  let cookieJar = []; // [name, value]
  const storage = { local: new MapC(), session: new MapC() };
  let storageOK = true;
  let document = null;

  // ------------------------------------------------------------ errors
  class DOMException extends Error {
    constructor(message = '', name = 'Error') {
      super(message);
      this.name = name;
    }
  }
  const err = (name, msg) => new DOMException(msg || name, name);

  // ------------------------------------------------------------ events
  class Event {
    constructor(type, init = {}) {
      if (arguments.length === 0) throw new TypeError("Failed to construct 'Event': 1 argument required.");
      this.type = String(type);
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.isTrusted = false;
      this.timeStamp = now() - perfOrigin;
      this.target = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this._stop = false;
      this._stopNow = false;
      this._path = [];
      this._passive = false;
    }
    get srcElement() { return this.target; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get cancelBubble() { return this._stop; }
    set cancelBubble(v) { if (v) this._stop = true; }
    preventDefault() { if (this.cancelable && !this._passive) this.defaultPrevented = true; }
    stopPropagation() { this._stop = true; }
    stopImmediatePropagation() { this._stop = this._stopNow = true; }
    composedPath() { return this._path.slice(); }
    initEvent(type, bubbles, cancelable) { this.type = String(type); this.bubbles = !!bubbles; this.cancelable = !!cancelable; }
  }
  Event.NONE = 0; Event.CAPTURING_PHASE = 1; Event.AT_TARGET = 2; Event.BUBBLING_PHASE = 3;
  class CustomEvent extends Event {
    constructor(type, init = {}) { super(type, init); this.detail = init.detail === undefined ? null : init.detail; }
    initCustomEvent(type, b, c, d) { this.initEvent(type, b, c); this.detail = d; }
  }
  class UIEvent extends Event {
    constructor(type, init = {}) { super(type, init); this.view = init.view || null; this.detail = init.detail || 0; }
  }
  class MouseEvent extends UIEvent {
    constructor(type, init = {}) {
      super(type, init);
      for (const k of ['screenX', 'screenY', 'clientX', 'clientY', 'button', 'buttons', 'movementX', 'movementY']) this[k] = init[k] || 0;
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!init[k];
      this.relatedTarget = init.relatedTarget || null;
    }
    get pageX() { return this.clientX + viewport.sx; }
    get pageY() { return this.clientY + viewport.sy; }
    get x() { return this.clientX; }
    get y() { return this.clientY; }
    get offsetX() { const r = this.target && this.target.getBoundingClientRect ? this.target.getBoundingClientRect() : null; return r ? this.clientX - r.left : 0; }
    get offsetY() { const r = this.target && this.target.getBoundingClientRect ? this.target.getBoundingClientRect() : null; return r ? this.clientY - r.top : 0; }
    get which() { return this.button + 1; }
    getModifierState(k) { return !!({ Control: this.ctrlKey, Shift: this.shiftKey, Alt: this.altKey, Meta: this.metaKey })[k]; }
  }
  class PointerEvent extends MouseEvent {
    constructor(type, init = {}) { super(type, init); this.pointerId = init.pointerId || 1; this.pointerType = init.pointerType || 'mouse'; this.isPrimary = true; this.width = 1; this.height = 1; this.pressure = 0; }
  }
  class WheelEvent extends MouseEvent {
    constructor(type, init = {}) { super(type, init); this.deltaX = init.deltaX || 0; this.deltaY = init.deltaY || 0; this.deltaZ = 0; this.deltaMode = 0; }
  }
  class KeyboardEvent extends UIEvent {
    constructor(type, init = {}) {
      super(type, init);
      this.key = init.key || '';
      this.code = init.code || '';
      this.location = init.location || 0;
      this.repeat = !!init.repeat;
      this.isComposing = false;
      for (const k of ['ctrlKey', 'shiftKey', 'altKey', 'metaKey']) this[k] = !!init[k];
    }
    get keyCode() { return keyCodeOf(this.key); }
    get which() { return keyCodeOf(this.key); }
    get charCode() { return this.type === 'keypress' && this.key.length === 1 ? this.key.charCodeAt(0) : 0; }
    getModifierState(k) { return !!({ Control: this.ctrlKey, Shift: this.shiftKey, Alt: this.altKey, Meta: this.metaKey })[k]; }
  }
  function keyCodeOf(k) {
    const named = { Enter: 13, Tab: 9, Escape: 27, Backspace: 8, Delete: 46, ' ': 32, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35, PageUp: 33, PageDown: 34, Shift: 16, Control: 17, Alt: 18, Meta: 91 };
    if (k in named) return named[k];
    if (k.length === 1) return k.toUpperCase().charCodeAt(0);
    const f = /^F(\d+)$/.exec(k);
    return f ? 111 + +f[1] : 0;
  }
  class FocusEvent extends UIEvent { constructor(t, i = {}) { super(t, i); this.relatedTarget = i.relatedTarget || null; } }
  class InputEvent extends UIEvent { constructor(t, i = {}) { super(t, i); this.data = i.data === undefined ? null : i.data; this.inputType = i.inputType || ''; this.isComposing = false; } }
  class SubmitEvent extends Event { constructor(t, i = {}) { super(t, i); this.submitter = i.submitter || null; } }
  class PopStateEvent extends Event { constructor(t, i = {}) { super(t, i); this.state = i.state === undefined ? null : i.state; } }
  class HashChangeEvent extends Event { constructor(t, i = {}) { super(t, i); this.oldURL = i.oldURL || ''; this.newURL = i.newURL || ''; } }
  class ErrorEvent extends Event { constructor(t, i = {}) { super(t, i); this.message = i.message || ''; this.error = i.error; this.filename = i.filename || ''; this.lineno = i.lineno || 0; this.colno = i.colno || 0; } }
  class ProgressEvent extends Event { constructor(t, i = {}) { super(t, i); this.lengthComputable = !!i.lengthComputable; this.loaded = i.loaded || 0; this.total = i.total || 0; } }
  class MessageEvent extends Event { constructor(t, i = {}) { super(t, i); this.data = i.data; this.origin = i.origin || ''; this.source = i.source || null; this.ports = []; this.lastEventId = ''; } }
  class PageTransitionEvent extends Event { constructor(t, i = {}) { super(t, i); this.persisted = false; } }
  class StorageEvent extends Event { constructor(t, i = {}) { super(t, i); Object.assign(this, { key: null, oldValue: null, newValue: null, url: '', storageArea: null }, i); } }
  class AnimationEvent extends Event {}
  class TransitionEvent extends Event {}

  const listeners = new WeakMapC(); // target -> Map(type -> [{fn, capture, once, passive}])
  class EventTarget {
    addEventListener(type, fn, opts) {
      if (!fn) return;
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const once = !!(opts && typeof opts === 'object' && opts.once);
      const passive = !!(opts && typeof opts === 'object' && opts.passive);
      let m = listeners.get(this);
      if (!m) listeners.set(this, (m = new MapC()));
      let l = m.get(type);
      if (!l) m.set(type, (l = []));
      if (l.some((x) => x.fn === fn && x.capture === capture)) return;
      const entry = { fn, capture, once, passive, removed: false };
      l.push(entry);
      const signal = opts && typeof opts === 'object' && opts.signal;
      if (signal) {
        if (signal.aborted) { entry.removed = true; l.splice(l.indexOf(entry), 1); return; }
        signal.addEventListener('abort', () => this.removeEventListener(type, fn, { capture }));
      }
    }
    removeEventListener(type, fn, opts) {
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const l = listeners.get(this) && listeners.get(this).get(type);
      if (!l) return;
      const i = l.findIndex((x) => x.fn === fn && x.capture === capture);
      if (i >= 0) { l[i].removed = true; l.splice(i, 1); }
    }
    dispatchEvent(ev) {
      if (!(ev instanceof Event)) throw new TypeError("Failed to execute 'dispatchEvent': parameter 1 is not of type 'Event'.");
      return dispatch(this, ev);
    }
  }
  function invoke(target, ev, phase) {
    const m = listeners.get(target);
    const l = m && m.get(ev.type);
    ev.currentTarget = target;
    ev.eventPhase = phase;
    // event handler attribute / property (runs in listener order position 0)
    if (phase !== 1) {
      const h = handlerOf(target, ev.type);
      if (h) {
        try {
          const r = h.call(target, ev);
          if (r === false && ev.type !== 'mouseover' && ev.type !== 'error') ev.preventDefault();
          if (ev.type === 'beforeunload' && typeof r === 'string') ev.preventDefault();
        } catch (e) {
          reportError(e, 'on' + ev.type);
        }
      }
    }
    if (!l) return;
    for (const x of l.slice()) {
      if (x.removed) continue;
      if (phase === 1 && !x.capture) continue;
      if (phase === 3 && x.capture) continue;
      if (x.once) target.removeEventListener(ev.type, x.fn, { capture: x.capture });
      ev._passive = x.passive;
      try {
        if (typeof x.fn === 'function') x.fn.call(target, ev);
        else if (x.fn && typeof x.fn.handleEvent === 'function') x.fn.handleEvent(ev);
      } catch (e) {
        reportError(e, ev.type + ' listener');
      }
      ev._passive = false;
      if (ev._stopNow) break;
    }
  }
  function dispatch(target, ev) {
    ev.target = target;
    const path = [];
    for (let n = target; n; n = n instanceof Node ? (n.parentNode || (n.nodeType === 9 ? win : null)) : null) {
      path.push(n);
      if (n === win) break;
    }
    if (target instanceof Node && target.nodeType === 9 && path[path.length - 1] !== win) path.push(win);
    // load events don't reach window (HTML §8.1.8.1)
    if (ev.type === 'load' && target !== win && path[path.length - 1] === win) path.pop();
    ev._path = path;
    for (let i = path.length - 1; i > 0 && !ev._stop; i--) invoke(path[i], ev, 1);
    if (!ev._stop) {
      // at target: capture listeners then bubble listeners
      ev.eventPhase = 2;
      invokeAtTarget(target, ev);
    }
    if (ev.bubbles) for (let i = 1; i < path.length && !ev._stop; i++) invoke(path[i], ev, 3);
    ev.currentTarget = null;
    ev.eventPhase = 0;
    return !ev.defaultPrevented;
  }
  function invokeAtTarget(target, ev) {
    const m = listeners.get(target);
    const l = m && m.get(ev.type);
    ev.currentTarget = target;
    const h = handlerOf(target, ev.type);
    if (h) {
      try {
        const r = h.call(target, ev);
        if (r === false) ev.preventDefault();
      } catch (e) {
        reportError(e, 'on' + ev.type);
      }
    }
    if (!l) return;
    for (const capture of [true, false]) {
      for (const x of l.slice()) {
        if (x.removed || x.capture !== capture) continue;
        if (x.once) target.removeEventListener(ev.type, x.fn, { capture: x.capture });
        ev._passive = x.passive;
        try {
          if (typeof x.fn === 'function') x.fn.call(target, ev);
          else if (x.fn && typeof x.fn.handleEvent === 'function') x.fn.handleEvent(ev);
        } catch (e) {
          reportError(e, ev.type + ' listener');
        }
        ev._passive = false;
        if (ev._stopNow) return;
      }
    }
  }

  // event handler properties and content attributes (onclick="…")
  const handlers = new WeakMapC(); // target -> {type: fn}
  const EVENT_NAMES = ('abort blur cancel change click close contextmenu dblclick error focus input invalid keydown keypress keyup load ' +
    'mousedown mouseenter mouseleave mousemove mouseout mouseover mouseup pointerdown pointerup pointermove pointerover pointerout pointerenter pointerleave ' +
    'reset resize scroll select submit toggle wheel focusin focusout DOMContentLoaded animationend transitionend touchstart touchend touchmove').split(' ');
  const WINDOW_EVENTS = 'hashchange popstate beforeunload unload pagehide pageshow message storage online offline unhandledrejection languagechange'.split(' ');
  function handlerOf(target, type) {
    const h = handlers.get(target);
    if (h && type in h) return h[type];
    if (target instanceof Element && target._attrs.has('on' + type)) {
      return compileHandler(target, 'on' + type, target._attrs.get('on' + type));
    }
    if (target === win && document && document.body && document.body._attrs.has('on' + type) && (type === 'load' || WINDOW_EVENTS.includes(type))) {
      return compileHandler(document.body, 'on' + type, document.body._attrs.get('on' + type));
    }
    return null;
  }
  const compiled = new WeakMapC();
  function compileHandler(el, name, code) {
    let c = compiled.get(el);
    if (!c) compiled.set(el, (c = {}));
    if (c[name] && c[name].code === code) return c[name].fn;
    let fn = null;
    try {
      // scope chain: element, its form, document (HTML §8.1.8.1)
      fn = new Function('event', 'with(this.ownerDocument||{}){with(this.form||{}){with(this){return (function(event){\n' + code + '\n}).call(this,event)}}}');
    } catch (e) {
      reportError(e, name + ' attribute');
    }
    c[name] = { code, fn };
    return fn;
  }
  function defineHandlers(obj, names) {
    for (const t of names) {
      ObjectDefine(obj, 'on' + t.toLowerCase(), {
        configurable: true,
        enumerable: true,
        get() { const h = handlers.get(this); return (h && h[t]) || null; },
        set(fn) {
          let h = handlers.get(this);
          if (!h) handlers.set(this, (h = {}));
          if (typeof fn === 'function') h[t] = fn;
          else delete h[t];
        },
      });
    }
  }

  // ------------------------------------------------------------ nodes
  const VOID = new SetC('area base br col embed hr img input link meta param source track wbr'.split(' '));
  const RAW = new SetC('script style xmp iframe noembed noframes plaintext'.split(' '));
  const SVG_NS = 'http://www.w3.org/2000/svg', HTML_NS = 'http://www.w3.org/1999/xhtml';

  class NodeList {
    constructor(get) { this._get = get; }
    get length() { return this._get().length; }
    item(i) { return this._get()[i] || null; }
    forEach(f, t) { this._get().slice().forEach((n, i) => f.call(t, n, i, this)); }
    entries() { return this._get().slice().entries(); }
    keys() { return this._get().slice().keys(); }
    values() { return this._get().slice().values(); }
    [Symbol.iterator]() { return this._get().slice()[Symbol.iterator](); }
  }
  class HTMLCollection extends NodeList {
    namedItem(n) { return this._get().find((e) => e.id === n || e.getAttribute('name') === n) || null; }
  }
  const indexed = (cls) => (get) =>
    new ProxyC(new cls(get), {
      get(t, k, r) {
        if (typeof k === 'string' && k.length && k.charCodeAt(0) >= 48 && k.charCodeAt(0) <= 57 && String(k >>> 0) === k) return get()[k >>> 0];
        if (cls === HTMLCollection && typeof k === 'string' && !(k in t)) return t.namedItem(k) || undefined;
        const v = Reflect.get(t, k, t);
        return typeof v === 'function' ? v.bind(t) : v;
      },
      has(t, k) {
        if (typeof k === 'string' && String(k >>> 0) === k) return (k >>> 0) < get().length;
        return k in t;
      },
      ownKeys(t) { return get().map((_, i) => String(i)).concat(['length']); },
      getOwnPropertyDescriptor(t, k) {
        if (typeof k === 'string' && String(k >>> 0) === k && (k >>> 0) < get().length) return { value: get()[k >>> 0], enumerable: true, configurable: true };
        if (k === 'length') return { value: get().length, enumerable: false, configurable: true };
        return undefined;
      },
    });
  const liveNodeList = indexed(NodeList);
  const liveCollection = indexed(HTMLCollection);
  function staticList(arr) {
    const a = arr.slice();
    a.item = (i) => a[i] || null;
    return a;
  }

  class Node extends EventTarget {
    constructor() {
      super();
      this._parent = null;
      this._kids = [];
      this._eid = undefined;
      this._doc = document;
    }
    get ownerDocument() { return this.nodeType === 9 ? null : this._doc; }
    get parentNode() { return this._parent; }
    get parentElement() { return this._parent && this._parent.nodeType === 1 ? this._parent : null; }
    get childNodes() { return this._cn || (this._cn = liveNodeList(() => this._kids)); }
    get firstChild() { return this._kids[0] || null; }
    get lastChild() { return this._kids[this._kids.length - 1] || null; }
    get previousSibling() { const p = this._parent; if (!p) return null; const i = p._kids.indexOf(this); return p._kids[i - 1] || null; }
    get nextSibling() { const p = this._parent; if (!p) return null; const i = p._kids.indexOf(this); return p._kids[i + 1] || null; }
    get isConnected() { let n = this; while (n._parent) n = n._parent; return n.nodeType === 9 && n === document; }
    get nodeValue() { return null; }
    set nodeValue(v) {}
    get textContent() { let s = ''; const walk = (n) => { for (const c of n._kids) { if (c.nodeType === 3 || c.nodeType === 4) s += c._data; else if (c.nodeType === 1 || c.nodeType === 11) walk(c); } }; walk(this); return s; }
    set textContent(v) {
      v = v === null || v === undefined ? '' : String(v);
      for (const c of this._kids.slice()) this.removeChild(c);
      if (v !== '') this.appendChild(this._doc.createTextNode(v));
    }
    get baseURI() { return docURL; }
    hasChildNodes() { return this._kids.length > 0; }
    getRootNode() { let n = this; while (n._parent) n = n._parent; return n; }
    contains(o) { for (let n = o; n; n = n._parent) if (n === this) return true; return false; }
    compareDocumentPosition(o) {
      if (o === this) return 0;
      if (this.contains(o)) return 20;
      if (o.contains(this)) return 10;
      if (this.getRootNode() !== o.getRootNode()) return 1 | 32;
      const order = [];
      const walk = (n) => { order.push(n); for (const c of n._kids) walk(c); };
      walk(this.getRootNode());
      return order.indexOf(o) > order.indexOf(this) ? 4 : 2;
    }
    isSameNode(o) { return o === this; }
    isEqualNode(o) {
      if (!o || o.nodeType !== this.nodeType || o.nodeName !== this.nodeName) return false;
      if (this.nodeType === 3 || this.nodeType === 8) return o._data === this._data;
      if (this.nodeType === 1) {
        if (o._attrs.size !== this._attrs.size) return false;
        for (const [k, v] of this._attrs) if (o._attrs.get(k) !== v) return false;
      }
      return this._kids.length === o._kids.length && this._kids.every((c, i) => c.isEqualNode(o._kids[i]));
    }
    normalize() {
      for (const c of this._kids.slice()) {
        if (c.nodeType === 3) {
          if (c._data === '') { this.removeChild(c); continue; }
          let n = c.nextSibling;
          while (n && n.nodeType === 3) { c.data += n._data; const nn = n.nextSibling; this.removeChild(n); n = nn; }
        } else c.normalize();
      }
    }
    appendChild(c) { return this.insertBefore(c, null); }
    insertBefore(c, ref) {
      if (!(c instanceof Node)) throw new TypeError("Failed to execute 'insertBefore' on 'Node': parameter 1 is not of type 'Node'.");
      if (this.nodeType !== 1 && this.nodeType !== 9 && this.nodeType !== 11) throw err('HierarchyRequestError', 'This node type does not support this method.');
      if (c.contains(this)) throw err('HierarchyRequestError', 'The new child element contains the parent.');
      if (ref && ref._parent !== this) throw err('NotFoundError', 'The node before which the new node is to be inserted is not a child of this node.');
      if (c.nodeType === 9) throw err('HierarchyRequestError', 'Nodes of type #document may not be inserted.');
      if (c === ref) ref = c.nextSibling;
      if (c.nodeType === 11) {
        for (const k of c._kids.slice()) this.insertBefore(k, ref);
        return c;
      }
      const old = c._parent;
      if (old) detach(c);
      const i = ref ? this._kids.indexOf(ref) : this._kids.length;
      this._kids.splice(i, 0, c);
      c._parent = this;
      adopt(c, this._doc || this);
      if (this._eid !== undefined) {
        ensureEngine(c);
        rec(['i', this._eid, c._eid, ref && ref._eid !== undefined ? ref._eid : nextEngineSibling(c)]);
      }
      queueMO(this, 'childList', { addedNodes: [c], previousSibling: this._kids[i - 1] || null, nextSibling: this._kids[i + 1] || null });
      if (c.isConnected) connected(c);
      return c;
    }
    removeChild(c) {
      if (!c || c._parent !== this) throw err('NotFoundError', 'The node to be removed is not a child of this node.');
      detach(c);
      return c;
    }
    replaceChild(n, old) {
      if (!old || old._parent !== this) throw err('NotFoundError', 'The node to be replaced is not a child of this node.');
      const ref = old.nextSibling === n ? n.nextSibling : old.nextSibling;
      this.removeChild(old);
      this.insertBefore(n, ref);
      return old;
    }
    cloneNode(deep) {
      const c = cloneShallow(this);
      if (deep) for (const k of this._kids) c.appendChild(k.cloneNode(true));
      if (this.nodeType === 1 && this._tag === 'template' && deep) for (const k of this.content._kids) c.content.appendChild(k.cloneNode(true));
      return c;
    }
    lookupNamespaceURI() { return null; }
  }
  for (const [k, v] of Object.entries({ ELEMENT_NODE: 1, ATTRIBUTE_NODE: 2, TEXT_NODE: 3, CDATA_SECTION_NODE: 4, PROCESSING_INSTRUCTION_NODE: 7, COMMENT_NODE: 8, DOCUMENT_NODE: 9, DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11, DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2, DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8, DOCUMENT_POSITION_CONTAINED_BY: 16 })) {
    Node[k] = v;
    Node.prototype[k] = v;
  }
  function adopt(n, doc) {
    if (n._doc === doc) return;
    n._doc = doc;
    for (const k of n._kids) adopt(k, doc);
  }
  // the engine id of the next sibling that the engine knows about (-1: append)
  function nextEngineSibling(c) {
    const p = c._parent;
    for (let i = p._kids.indexOf(c) + 1; i < p._kids.length; i++) if (p._kids[i]._eid !== undefined) return p._kids[i]._eid;
    return -1;
  }
  function detach(c) {
    const p = c._parent;
    if (!p) return;
    const wasConnected = c.isConnected;
    const i = p._kids.indexOf(c);
    p._kids.splice(i, 1);
    c._parent = null;
    if (c._eid !== undefined && p._eid !== undefined) rec(['r', c._eid]);
    queueMO(p, 'childList', { removedNodes: [c], previousSibling: p._kids[i - 1] || null, nextSibling: p._kids[i] || null });
    if (wasConnected) disconnected(c);
  }
  // Give a node (and its subtree) an engine identity, emitting create records.
  function ensureEngine(n) {
    if (n._eid !== undefined) return;
    if (nextId >= 1000000) throw err('QuotaExceededError', 'Too many DOM nodes');
    n._eid = nextId++;
    byId.set(n._eid, n);
    if (n.nodeType === 1) {
      const attrs = [];
      for (const [k, v] of n._attrs) attrs.push([k, v]);
      rec(['e', n._eid, n._tag, attrs]);
      if (n._value !== undefined) rec(['v', n._eid, n._value]);
      if (n._checked !== undefined) rec(['k', n._eid, n._checked]);
    } else if (n.nodeType === 3 || n.nodeType === 4) rec(['t', n._eid, n._data]);
    else rec(['c', n._eid, n._data || '']);
    if (n.nodeType === 1) for (const k of n._kids) { ensureEngine(k); rec(['i', n._eid, k._eid, -1]); }
  }
  function cloneShallow(n) {
    const d = n._doc || document;
    switch (n.nodeType) {
      case 1: {
        const e = d._make(n._tag, n._ns);
        for (const [k, v] of n._attrs) e._attrs.set(k, v);
        if (n._value !== undefined) e._value = n._value;
        if (n._checked !== undefined) e._checked = n._checked;
        return e;
      }
      case 3: return d.createTextNode(n._data);
      case 8: return d.createComment(n._data);
      case 11: return d.createDocumentFragment();
      case 10: return new DocumentType(n.name);
      default: throw err('NotSupportedError', 'Cannot clone this node');
    }
  }

  class CharacterData extends Node {
    constructor(data) { super(); this._data = String(data); }
    get data() { return this._data; }
    set data(v) {
      v = v === null ? '' : String(v);
      const old = this._data;
      this._data = v;
      if (this._eid !== undefined) rec(['d', this._eid, v]);
      queueMO(this, 'characterData', { oldValue: old });
    }
    get nodeValue() { return this._data; }
    set nodeValue(v) { this.data = v; }
    get textContent() { return this._data; }
    set textContent(v) { this.data = v; }
    get length() { return this._data.length; }
    appendData(s) { this.data = this._data + s; }
    insertData(o, s) { this.data = this._data.slice(0, o) + s + this._data.slice(o); }
    deleteData(o, n) { this.data = this._data.slice(0, o) + this._data.slice(o + n); }
    replaceData(o, n, s) { this.data = this._data.slice(0, o) + s + this._data.slice(o + n); }
    substringData(o, n) { return this._data.substr(o, n); }
    get previousElementSibling() { return siblingEl(this, -1); }
    get nextElementSibling() { return siblingEl(this, 1); }
    remove() { if (this._parent) this._parent.removeChild(this); }
    before(...n) { insertNodes(this._parent, this, n); }
    after(...n) { insertNodes(this._parent, this.nextSibling, n); }
    replaceWith(...n) { const p = this._parent; if (!p) return; const nx = this.nextSibling; p.removeChild(this); insertNodes(p, nx, n); }
  }
  class Text extends CharacterData {
    constructor(d = '') { super(d); }
    get nodeType() { return 3; }
    get nodeName() { return '#text'; }
    get wholeText() { return this._data; }
    splitText(o) {
      const t = this._doc.createTextNode(this._data.slice(o));
      this.data = this._data.slice(0, o);
      if (this._parent) this._parent.insertBefore(t, this.nextSibling);
      return t;
    }
  }
  class CDATASection extends Text { get nodeType() { return 4; } get nodeName() { return '#cdata-section'; } }
  class Comment extends CharacterData {
    constructor(d = '') { super(d); }
    get nodeType() { return 8; }
    get nodeName() { return '#comment'; }
  }
  class DocumentType extends Node {
    constructor(name) { super(); this.name = name; this.publicId = ''; this.systemId = ''; }
    get nodeType() { return 10; }
    get nodeName() { return this.name; }
    remove() { if (this._parent) this._parent.removeChild(this); }
  }
  function siblingEl(n, dir) {
    const p = n._parent;
    if (!p) return null;
    const k = p._kids;
    for (let i = k.indexOf(n) + dir; i >= 0 && i < k.length; i += dir) if (k[i].nodeType === 1) return k[i];
    return null;
  }
  function toNode(x, doc) { return x instanceof Node ? x : doc.createTextNode(String(x)); }
  function insertNodes(parent, ref, nodes) {
    if (!parent) return;
    const doc = parent._doc || parent;
    if (nodes.length === 1) { parent.insertBefore(toNode(nodes[0], doc), ref); return; }
    const f = doc.createDocumentFragment();
    for (const n of nodes) f.appendChild(toNode(n, doc));
    parent.insertBefore(f, ref);
  }

  // ParentNode mixin
  const ParentNode = {
    get children() { return this._ch || (this._ch = liveCollection(() => this._kids.filter((k) => k.nodeType === 1))); },
    get childElementCount() { return this._kids.filter((k) => k.nodeType === 1).length; },
    get firstElementChild() { return this._kids.find((k) => k.nodeType === 1) || null; },
    get lastElementChild() { for (let i = this._kids.length - 1; i >= 0; i--) if (this._kids[i].nodeType === 1) return this._kids[i]; return null; },
    append(...n) { insertNodes(this, null, n); },
    prepend(...n) { insertNodes(this, this.firstChild, n); },
    replaceChildren(...n) { for (const c of this._kids.slice()) this.removeChild(c); insertNodes(this, null, n); },
    querySelector(s) { const m = compileSelector(s, this); return findFirst(this, m); },
    querySelectorAll(s) { const m = compileSelector(s, this); return staticList(findAll(this, m)); },
    getElementsByTagName(t) {
      t = String(t).toLowerCase();
      return liveCollection(() => findAll(this, (e) => t === '*' || e._tag === t));
    },
    getElementsByClassName(c) {
      const cls = String(c).split(/\s+/).filter(Boolean);
      return liveCollection(() => findAll(this, (e) => cls.every((x) => e.classList.contains(x))));
    },
    getElementsByName(n) { return staticList(findAll(this, (e) => e._attrs.get('name') === String(n))); },
  };
  function mixin(cls, obj) {
    for (const k of Object.getOwnPropertyNames(obj)) ObjectDefine(cls.prototype, k, Object.getOwnPropertyDescriptor(obj, k));
  }
  function findFirst(root, m) {
    const stack = root._kids.slice().reverse();
    while (stack.length) {
      const n = stack.pop();
      if (n.nodeType !== 1) continue;
      if (m(n)) return n;
      for (let i = n._kids.length - 1; i >= 0; i--) stack.push(n._kids[i]);
    }
    return null;
  }
  function findAll(root, m) {
    const out = [];
    const stack = root._kids.slice().reverse();
    while (stack.length) {
      const n = stack.pop();
      if (n.nodeType !== 1) continue;
      if (m(n)) out.push(n);
      for (let i = n._kids.length - 1; i >= 0; i--) stack.push(n._kids[i]);
    }
    return out;
  }

  class DocumentFragment extends Node {
    get nodeType() { return 11; }
    get nodeName() { return '#document-fragment'; }
    getElementById(id) { return findFirst(this, (e) => e._attrs.get('id') === String(id)); }
  }
  mixin(DocumentFragment, ParentNode);

  // ------------------------------------------------------------ attributes, classList, style, dataset
  class Attr {
    constructor(el, name) { this.ownerElement = el; this.name = name; this.localName = name; this.namespaceURI = null; this.prefix = null; this.specified = true; }
    get value() { return this.ownerElement._attrs.get(this.name) || ''; }
    set value(v) { this.ownerElement.setAttribute(this.name, v); }
    get nodeName() { return this.name; }
    get nodeValue() { return this.value; }
    get nodeType() { return 2; }
  }
  class DOMTokenList {
    constructor(el, attr) { this._el = el; this._attr = attr; }
    _get() { return (this._el._attrs.get(this._attr) || '').split(/[ \t\n\f\r]+/).filter(Boolean); }
    _set(list) { this._el.setAttribute(this._attr, list.join(' ')); }
    get length() { return this._get().length; }
    get value() { return this._el._attrs.get(this._attr) || ''; }
    set value(v) { this._el.setAttribute(this._attr, v); }
    item(i) { return this._get()[i] || null; }
    contains(t) { return this._get().includes(String(t)); }
    add(...t) {
      const l = this._get();
      let changed = false;
      for (const x of t) {
        if (x === '' || /\s/.test(x)) throw err(x === '' ? 'SyntaxError' : 'InvalidCharacterError', 'The token provided contains invalid characters.');
        if (!l.includes(String(x))) { l.push(String(x)); changed = true; }
      }
      if (changed || !this._el._attrs.has(this._attr)) this._set(l);
    }
    remove(...t) { const l = this._get(); const n = l.filter((x) => !t.includes(x)); if (n.length !== l.length || this._el._attrs.has(this._attr)) this._set(n); }
    toggle(t, force) {
      const has = this.contains(t);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.add(t);
      else if (!want && has) this.remove(t);
      return want;
    }
    replace(a, b) { const l = this._get(); const i = l.indexOf(a); if (i < 0) return false; l[i] = b; this._set(l.filter((x, j) => l.indexOf(x) === j)); return true; }
    supports() { return true; }
    forEach(f, t) { this._get().forEach((x, i) => f.call(t, x, i, this)); }
    toString() { return this.value; }
    [Symbol.iterator]() { return this._get()[Symbol.iterator](); }
    entries() { return this._get().entries(); }
    keys() { return this._get().keys(); }
    values() { return this._get().values(); }
  }
  const camel = (s) => s.replace(/-([a-z])/g, (_, c) => c.toUpperCase());
  const kebab = (s) => (s.startsWith('webkit') || s.startsWith('moz') || s.startsWith('ms') ? '-' : '') + s.replace(/[A-Z]/g, (c) => '-' + c.toLowerCase());
  function parseDecls(text) {
    const out = [];
    let depth = 0, quote = '', start = 0;
    const parts = [];
    for (let i = 0; i <= text.length; i++) {
      const c = text[i];
      if (quote) { if (c === quote) quote = ''; continue; }
      if (c === '"' || c === "'") quote = c;
      else if (c === '(') depth++;
      else if (c === ')') depth--;
      else if ((c === ';' && depth === 0) || i === text.length) { parts.push(text.slice(start, i)); start = i + 1; }
    }
    for (const p of parts) {
      const i = p.indexOf(':');
      if (i < 0) continue;
      const name = p.slice(0, i).trim().toLowerCase();
      let value = p.slice(i + 1).trim();
      let prio = '';
      const m = /!\s*important\s*$/i.exec(value);
      if (m) { prio = 'important'; value = value.slice(0, m.index).trim(); }
      if (name) out.push([name, value, prio]);
    }
    return out;
  }
  class CSSStyleDeclaration {
    constructor(el) { this._el = el; }
    _decls() { return this._el ? parseDecls(this._el._attrs.get('style') || '') : (this._own || []); }
    _write(d) {
      const text = d.map(([k, v, p]) => k + ': ' + v + (p ? ' !important' : '') + ';').join(' ');
      if (this._el) this._el.setAttribute('style', text);
      else this._own = d;
    }
    get cssText() { return this._decls().map(([k, v, p]) => k + ': ' + v + (p ? ' !important' : '') + ';').join(' '); }
    set cssText(v) { this._write(parseDecls(String(v))); }
    get length() { return this._decls().length; }
    item(i) { const d = this._decls()[i]; return d ? d[0] : ''; }
    getPropertyValue(n) { n = String(n).toLowerCase(); const d = this._decls().filter((x) => x[0] === n).pop(); return d ? d[1] : ''; }
    getPropertyPriority(n) { const d = this._decls().filter((x) => x[0] === n).pop(); return d ? d[2] : ''; }
    setProperty(n, v, prio) {
      n = n.startsWith('--') ? n : String(n).toLowerCase();
      if (v === null || v === undefined || v === '') return this.removeProperty(n);
      const d = this._decls().filter((x) => x[0] !== n);
      d.push([n, String(v), prio ? 'important' : '']);
      this._write(d);
    }
    removeProperty(n) { const d = this._decls(); const old = this.getPropertyValue(n); this._write(d.filter((x) => x[0] !== n)); return old; }
  }
  const styleProxy = (el) =>
    new ProxyC(new CSSStyleDeclaration(el), {
      get(t, k) {
        if (typeof k !== 'string' || k in t) { const v = t[k]; return typeof v === 'function' ? v.bind(t) : v; }
        if (k === 'cssFloat') return t.getPropertyValue('float');
        if (String(k >>> 0) === k) return t.item(k >>> 0);
        return t.getPropertyValue(kebab(k));
      },
      set(t, k, v) {
        if (typeof k !== 'string' || k in t || k.startsWith('_')) { t[k] = v; return true; }
        t.setProperty(k === 'cssFloat' ? 'float' : kebab(k), v === null ? '' : typeof v === 'number' && v !== 0 && !/opacity|z-?index|flex|order|line-?height|weight|zoom/i.test(k) ? v + 'px' : v);
        return true;
      },
    });
  const datasetProxy = (el) =>
    new ProxyC({}, {
      get(t, k) { if (typeof k !== 'string') return undefined; const v = el._attrs.get('data-' + kebab(k).replace(/^-/, '')); return v === undefined ? undefined : v; },
      set(t, k, v) { el.setAttribute('data-' + kebab(k).replace(/^-/, ''), v); return true; },
      deleteProperty(t, k) { el.removeAttribute('data-' + kebab(k).replace(/^-/, '')); return true; },
      has(t, k) { return el._attrs.has('data-' + kebab(String(k)).replace(/^-/, '')); },
      ownKeys() { return [...el._attrs.keys()].filter((k) => k.startsWith('data-')).map((k) => camel(k.slice(5))); },
      getOwnPropertyDescriptor(t, k) { const v = el._attrs.get('data-' + kebab(String(k))); return v === undefined ? undefined : { value: v, enumerable: true, configurable: true, writable: true }; },
    });

  // ------------------------------------------------------------ elements
  class Element extends Node {
    constructor(tag, ns) {
      super();
      this._tag = tag;
      this._ns = ns || HTML_NS;
      this._attrs = new MapC();
    }
    get nodeType() { return 1; }
    get nodeName() { return this.tagName; }
    get tagName() { return this._ns === HTML_NS ? this._tag.toUpperCase() : this._tag; }
    get localName() { return this._tag; }
    get namespaceURI() { return this._ns; }
    get prefix() { return null; }
    get id() { return this._attrs.get('id') || ''; }
    set id(v) { this.setAttribute('id', v); }
    get className() { return this._attrs.get('class') || ''; }
    set className(v) { this.setAttribute('class', v); }
    get classList() { return this._cl || (this._cl = new DOMTokenList(this, 'class')); }
    set classList(v) { this.setAttribute('class', v); }
    get style() { return this._st || (this._st = styleProxy(this)); }
    set style(v) { this.setAttribute('style', v); }
    get dataset() { return this._ds || (this._ds = datasetProxy(this)); }
    get attributes() {
      const list = [...this._attrs.keys()].map((k) => new Attr(this, k));
      list.getNamedItem = (n) => (this._attrs.has(String(n).toLowerCase()) ? new Attr(this, String(n).toLowerCase()) : null);
      list.item = (i) => list[i] || null;
      list.removeNamedItem = (n) => this.removeAttribute(n);
      list.setNamedItem = (a) => this.setAttribute(a.name, a.value);
      for (const a of list.slice()) if (!(a.name in list)) list[a.name] = a;
      return list;
    }
    _name(n) { n = String(n); return this._ns === HTML_NS ? n.toLowerCase() : n; }
    getAttribute(n) { const v = this._attrs.get(this._name(n)); return v === undefined ? null : v; }
    getAttributeNS(ns, n) { return this.getAttribute(n); }
    getAttributeNames() { return [...this._attrs.keys()]; }
    getAttributeNode(n) { return this.hasAttribute(n) ? new Attr(this, this._name(n)) : null; }
    hasAttribute(n) { return this._attrs.has(this._name(n)); }
    hasAttributeNS(ns, n) { return this.hasAttribute(n); }
    hasAttributes() { return this._attrs.size > 0; }
    setAttribute(n, v) {
      n = this._name(n);
      if (!/^[^\s"'>\/=\x00-\x1f\x7f]+$/.test(n)) throw err('InvalidCharacterError', "'" + n + "' is not a valid attribute name.");
      v = String(v);
      const old = this._attrs.get(n);
      this._attrs.set(n, v);
      if (this._eid !== undefined && old !== v) rec(['a', this._eid, n, v]);
      if (old !== v) { queueMO(this, 'attributes', { attributeName: n, oldValue: old === undefined ? null : old }); attrChanged(this, n, old, v); }
    }
    setAttributeNS(ns, n, v) { this.setAttribute(n.includes(':') ? n.split(':').pop() : n, v); }
    removeAttribute(n) {
      n = this._name(n);
      if (!this._attrs.has(n)) return;
      const old = this._attrs.get(n);
      this._attrs.delete(n);
      if (this._eid !== undefined) rec(['a', this._eid, n, null]);
      queueMO(this, 'attributes', { attributeName: n, oldValue: old });
      attrChanged(this, n, old, null);
    }
    removeAttributeNS(ns, n) { this.removeAttribute(n); }
    toggleAttribute(n, force) {
      const has = this.hasAttribute(n);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.setAttribute(n, '');
      if (!want && has) this.removeAttribute(n);
      return want;
    }
    get previousElementSibling() { return siblingEl(this, -1); }
    get nextElementSibling() { return siblingEl(this, 1); }
    remove() { if (this._parent) this._parent.removeChild(this); }
    before(...n) { insertNodes(this._parent, this, n); }
    after(...n) { insertNodes(this._parent, this.nextSibling, n); }
    replaceWith(...n) { const p = this._parent; if (!p) return; const nx = this.nextSibling; p.removeChild(this); insertNodes(p, nx, n); }
    matches(s) { return compileSelector(s, this)(this); }
    webkitMatchesSelector(s) { return this.matches(s); }
    msMatchesSelector(s) { return this.matches(s); }
    closest(s) { const m = compileSelector(s, this); for (let n = this; n && n.nodeType === 1; n = n._parent) if (m(n)) return n; return null; }
    get innerHTML() { return (this._tag === 'template' ? this.content : this)._kids.map((c) => serialize(c, this)).join(''); }
    set innerHTML(html) {
      const target = this._tag === 'template' ? this.content : this;
      const frag = parseFragment(String(html === null ? '' : html), this._tag);
      for (const c of target._kids.slice()) target.removeChild(c);
      target.appendChild(frag);
    }
    get outerHTML() { return serialize(this, this._parent); }
    set outerHTML(html) {
      const p = this._parent;
      if (!p) return;
      if (p.nodeType === 9) throw err('NoModificationAllowedError', 'Cannot set outerHTML on the root element.');
      const frag = parseFragment(String(html), p.nodeType === 1 ? p._tag : 'body');
      p.replaceChild(frag, this);
    }
    insertAdjacentHTML(pos, html) {
      pos = String(pos).toLowerCase();
      const ctx = pos === 'beforebegin' || pos === 'afterend' ? this._parent : this;
      if (!ctx) return;
      const frag = parseFragment(String(html), ctx.nodeType === 1 ? ctx._tag : 'body');
      this.insertAdjacentElement(pos, frag);
    }
    insertAdjacentElement(pos, el) {
      switch (String(pos).toLowerCase()) {
        case 'beforebegin': if (this._parent) this._parent.insertBefore(el, this); break;
        case 'afterbegin': this.insertBefore(el, this.firstChild); break;
        case 'beforeend': this.appendChild(el); break;
        case 'afterend': if (this._parent) this._parent.insertBefore(el, this.nextSibling); break;
        default: throw err('SyntaxError', 'Invalid position');
      }
      return el;
    }
    insertAdjacentText(pos, t) { this.insertAdjacentElement(pos, this._doc.createTextNode(t)); }
    get innerText() { return innerText(this); }
    set innerText(v) { this.textContent = v; }
    get outerText() { return this.innerText; }
    // geometry (from the last layout; document coordinates)
    _rect() { const r = this._eid !== undefined ? rects.get(this._eid) : null; return r || null; }
    getBoundingClientRect() {
      const r = this._rect() || [0, 0, 0, 0];
      return new DOMRect(r[0] - viewport.sx, r[1] - viewport.sy, r[2], r[3]);
    }
    getClientRects() { const r = this._rect(); return r ? [this.getBoundingClientRect()] : []; }
    get offsetWidth() { const r = this._rect(); return r ? Math.round(r[2]) : 0; }
    get offsetHeight() { const r = this._rect(); return r ? Math.round(r[3]) : 0; }
    get offsetLeft() { const r = this._rect(); const p = this.offsetParent; const pr = p && p !== this._doc.body ? p._rect() : null; return r ? Math.round(r[0] - (pr ? pr[0] : 0)) : 0; }
    get offsetTop() { const r = this._rect(); const p = this.offsetParent; const pr = p && p !== this._doc.body ? p._rect() : null; return r ? Math.round(r[1] - (pr ? pr[1] : 0)) : 0; }
    get offsetParent() {
      if (!this._rect()) return null;
      for (let p = this._parent; p && p.nodeType === 1; p = p._parent) {
        const st = p._attrs.get('style') || '';
        if (/position\s*:\s*(relative|absolute|fixed|sticky)/.test(st) || p._tag === 'td' || p._tag === 'th' || p._tag === 'table' || p._tag === 'body') return p;
      }
      return this._doc.body;
    }
    get clientWidth() { if (this === this._doc.documentElement) return viewport.w; const r = this._rect(); return r ? Math.round(r[2]) : 0; }
    get clientHeight() { if (this === this._doc.documentElement) return viewport.h; const r = this._rect(); return r ? Math.round(r[3]) : 0; }
    get clientTop() { return 0; }
    get clientLeft() { return 0; }
    get scrollWidth() { if (this === this._doc.documentElement || this === this._doc.body) return viewport.docW; return this.clientWidth; }
    get scrollHeight() { if (this === this._doc.documentElement || this === this._doc.body) return viewport.docH; return this.clientHeight; }
    get scrollTop() { return this === this._doc.documentElement || this === this._doc.scrollingElement ? viewport.sy : 0; }
    set scrollTop(v) { if (this === this._doc.documentElement || this === this._doc.body) win.scrollTo(viewport.sx, v); }
    get scrollLeft() { return 0; }
    set scrollLeft(v) {}
    scrollIntoView(opt) {
      const r = this._rect();
      if (!r) return;
      let y = r[1];
      if (opt && typeof opt === 'object' && opt.block === 'center') y = r[1] - (viewport.h - r[3]) / 2;
      else if (opt && typeof opt === 'object' && opt.block === 'end') y = r[1] + r[3] - viewport.h;
      else if (opt === false) y = r[1] + r[3] - viewport.h;
      win.scrollTo(0, y);
    }
    scrollTo() {}
    scrollBy() {}
    scroll() {}
    focus() {
      if (!focusable(this)) return;
      setFocus(this, true);
    }
    blur() { if (document.activeElement === this) setFocus(null, true); }
    click() {
      if (this._clicking) return;
      this._clicking = true;
      try {
        const ev = new MouseEvent('click', { bubbles: true, cancelable: true, composed: true, view: win });
        activateClick(this, ev, false);
      } finally {
        this._clicking = false;
      }
    }
    attachShadow() { throw err('NotSupportedError', 'Shadow DOM is not supported by this browser.'); }
    animate() { const a = { finished: PromiseC.resolve(), cancel() {}, play() {}, pause() {}, finish() {}, onfinish: null, addEventListener() {} }; return a; }
    getAnimations() { return []; }
    requestFullscreen() { return PromiseC.reject(err('NotSupportedError', 'Fullscreen is not available')); }
    setPointerCapture() {}
    releasePointerCapture() {}
    hasPointerCapture() { return false; }
    computedStyleMap() { return new MapC(); }
    checkVisibility() { return !!this._rect(); }
  }
  mixin(Element, ParentNode);
  defineHandlers(Element.prototype, EVENT_NAMES);

  function focusable(el) {
    if (el.hasAttribute('disabled')) return false;
    return /^(input|select|textarea|button|a|iframe|summary)$/.test(el._tag) || el.hasAttribute('tabindex') || el.hasAttribute('contenteditable');
  }
  let focused = null;
  function setFocus(el, fromScript) {
    if (focused === el) return;
    const old = focused;
    focused = el;
    if (old && old.isConnected) {
      dispatch(old, new FocusEvent('blur', { relatedTarget: el }));
      dispatch(old, new FocusEvent('focusout', { bubbles: true, relatedTarget: el }));
      if (old._changedSinceFocus) { old._changedSinceFocus = false; dispatch(old, new Event('change', { bubbles: true })); }
    }
    if (el) {
      dispatch(el, new FocusEvent('focus', { relatedTarget: old }));
      dispatch(el, new FocusEvent('focusin', { bubbles: true, relatedTarget: old }));
      if (fromScript) send({ op: 'focus', node: el._eid === undefined ? -1 : el._eid });
    }
  }

  // HTML element interfaces (for instanceof checks and IDL attributes)
  class HTMLElement extends Element {
    get hidden() { return this.hasAttribute('hidden'); }
    set hidden(v) { this.toggleAttribute('hidden', !!v); }
    get title() { return this.getAttribute('title') || ''; }
    set title(v) { this.setAttribute('title', v); }
    get lang() { return this.getAttribute('lang') || ''; }
    set lang(v) { this.setAttribute('lang', v); }
    get dir() { return this.getAttribute('dir') || ''; }
    set dir(v) { this.setAttribute('dir', v); }
    get tabIndex() { const t = parseInt(this.getAttribute('tabindex'), 10); return isNaN(t) ? (focusable(this) ? 0 : -1) : t; }
    set tabIndex(v) { this.setAttribute('tabindex', v); }
    get accessKey() { return this.getAttribute('accesskey') || ''; }
    get draggable() { return this.getAttribute('draggable') === 'true'; }
    get contentEditable() { return this.getAttribute('contenteditable') || 'inherit'; }
    get isContentEditable() { return this.hasAttribute('contenteditable'); }
    get inert() { return this.hasAttribute('inert'); }
  }
  class HTMLUnknownElement extends HTMLElement {}
  class SVGElement extends Element {
    get ownerSVGElement() { return this.closest('svg'); }
    get className() { return { baseVal: this._attrs.get('class') || '', animVal: this._attrs.get('class') || '' }; }
    set className(v) { this.setAttribute('class', v); }
  }
  class SVGSVGElement extends SVGElement {}
  const reflect = (cls, props) => {
    for (const p of props) {
      const [prop, attr, kind] = typeof p === 'string' ? [p, p.toLowerCase(), 's'] : p;
      ObjectDefine(cls.prototype, prop, {
        configurable: true,
        get() {
          if (kind === 'b') return this.hasAttribute(attr);
          if (kind === 'n') { const v = parseInt(this.getAttribute(attr), 10); return isNaN(v) ? 0 : v; }
          if (kind === 'u') { const v = this.getAttribute(attr); return v === null ? '' : resolveURL(v); }
          return this.getAttribute(attr) || '';
        },
        set(v) {
          if (kind === 'b') this.toggleAttribute(attr, !!v);
          else this.setAttribute(attr, v);
        },
      });
    }
  };
  const urlParts = (cls, attr) => {
    for (const part of ['protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin', 'username', 'password']) {
      ObjectDefine(cls.prototype, part, {
        configurable: true,
        get() { try { return new URL(this.getAttribute(attr) || '', docURL)[part]; } catch (e) { return ''; } },
        set(v) { try { const u = new URL(this.getAttribute(attr) || '', docURL); u[part] = v; this.setAttribute(attr, u.href); } catch (e) {} },
      });
    }
  };
  class HTMLAnchorElement extends HTMLElement { toString() { return this.href; } get text() { return this.textContent; } set text(v) { this.textContent = v; } get relList() { return new DOMTokenList(this, 'rel'); } }
  reflect(HTMLAnchorElement, [['href', 'href', 'u'], 'target', 'rel', 'download', 'hreflang', 'type', 'name', 'referrerPolicy']);
  urlParts(HTMLAnchorElement, 'href');
  class HTMLAreaElement extends HTMLElement {}
  reflect(HTMLAreaElement, [['href', 'href', 'u'], 'target', 'alt', 'shape', 'coords']);
  class HTMLImageElement extends HTMLElement {
    get naturalWidth() { return this._natural ? this._natural[0] : 0; }
    get naturalHeight() { return this._natural ? this._natural[1] : 0; }
    get complete() { return !this.getAttribute('src') || !!this._done; }
    get width() { const a = parseInt(this.getAttribute('width'), 10); return isNaN(a) ? this.offsetWidth : a; }
    set width(v) { this.setAttribute('width', v); }
    get height() { const a = parseInt(this.getAttribute('height'), 10); return isNaN(a) ? this.offsetHeight : a; }
    set height(v) { this.setAttribute('height', v); }
    get currentSrc() { return this.src; }
    decode() { return PromiseC.resolve(); }
  }
  reflect(HTMLImageElement, [['src', 'src', 'u'], 'alt', 'srcset', 'sizes', 'crossOrigin', 'useMap', ['isMap', 'ismap', 'b'], 'loading', 'decoding', 'referrerPolicy']);
  class HTMLScriptElement extends HTMLElement {
    get text() { return this.textContent; }
    set text(v) { this.textContent = v; }
    get async() { return this._forceAsync !== undefined ? this._forceAsync : this.hasAttribute('async'); }
    set async(v) { this._forceAsync = undefined; this.toggleAttribute('async', !!v); }
  }
  reflect(HTMLScriptElement, [['src', 'src', 'u'], 'type', 'charset', ['defer', 'defer', 'b'], ['noModule', 'nomodule', 'b'], 'crossOrigin', 'integrity', 'referrerPolicy']);
  HTMLScriptElement.supports = (t) => t === 'classic';
  class HTMLLinkElement extends HTMLElement { get relList() { return new DOMTokenList(this, 'rel'); } get sheet() { return null; } }
  reflect(HTMLLinkElement, [['href', 'href', 'u'], 'rel', 'media', 'type', 'as', 'crossOrigin', 'integrity', 'hreflang', 'sizes', ['disabled', 'disabled', 'b']]);
  class HTMLStyleElement extends HTMLElement { get sheet() { return null; } }
  reflect(HTMLStyleElement, ['media', 'type', ['disabled', 'disabled', 'b']]);
  class HTMLMetaElement extends HTMLElement {}
  reflect(HTMLMetaElement, ['name', 'content', ['httpEquiv', 'http-equiv'], 'charset']);
  class HTMLTemplateElement extends HTMLElement {
    get content() { if (!this._content) { this._content = new DocumentFragment(); this._content._doc = this._doc; } return this._content; }
  }
  class HTMLIFrameElement extends HTMLElement { get contentWindow() { return null; } get contentDocument() { return null; } }
  reflect(HTMLIFrameElement, [['src', 'src', 'u'], 'name', 'width', 'height', 'allow', 'loading', 'srcdoc']);
  class HTMLCanvasElement extends HTMLElement {
    getContext() { return null; }
    toDataURL() { return 'data:,'; }
    toBlob(cb) { cb(null); }
    get width() { return parseInt(this.getAttribute('width'), 10) || 300; }
    set width(v) { this.setAttribute('width', v); }
    get height() { return parseInt(this.getAttribute('height'), 10) || 150; }
    set height(v) { this.setAttribute('height', v); }
  }
  class HTMLMediaElement extends HTMLElement {
    play() { return PromiseC.reject(err('NotSupportedError', 'Media playback is not supported')); }
    pause() {}
    load() {}
    canPlayType() { return ''; }
    get paused() { return true; }
  }
  reflect(HTMLMediaElement, [['src', 'src', 'u'], ['controls', 'controls', 'b'], ['autoplay', 'autoplay', 'b'], ['loop', 'loop', 'b'], ['muted', 'muted', 'b'], 'preload', 'poster']);
  class HTMLVideoElement extends HTMLMediaElement {}
  class HTMLAudioElement extends HTMLMediaElement {}
  class HTMLDetailsElement extends HTMLElement {}
  reflect(HTMLDetailsElement, [['open', 'open', 'b']]);
  class HTMLDialogElement extends HTMLElement {
    show() { this.setAttribute('open', ''); }
    showModal() { this.setAttribute('open', ''); }
    close(v) { if (v !== undefined) this.returnValue = String(v); this.removeAttribute('open'); dispatch(this, new Event('close')); }
  }
  reflect(HTMLDialogElement, [['open', 'open', 'b']]);
  class HTMLLabelElement extends HTMLElement {
    get control() { const f = this.getAttribute('for'); return f ? this._doc.getElementById(f) : this.querySelector('input,select,textarea,button'); }
    get form() { const c = this.control; return c ? c.form : null; }
  }
  reflect(HTMLLabelElement, [['htmlFor', 'for']]);
  class HTMLTableElement extends HTMLElement {
    get rows() { return staticList(findAll(this, (e) => e._tag === 'tr' && e.closest('table') === this)); }
    get tBodies() { return staticList(this._kids.filter((k) => k._tag === 'tbody')); }
    get tHead() { return this._kids.find((k) => k._tag === 'thead') || null; }
    get tFoot() { return this._kids.find((k) => k._tag === 'tfoot') || null; }
    get caption() { return this._kids.find((k) => k._tag === 'caption') || null; }
    insertRow(i = -1) { let b = this.tBodies[0]; if (!b) { b = this._doc.createElement('tbody'); this.appendChild(b); } return b.insertRow(i); }
    deleteRow(i) { const r = this.rows[i < 0 ? this.rows.length - 1 : i]; if (r) r.remove(); }
    createTHead() { let h = this.tHead; if (!h) { h = this._doc.createElement('thead'); this.insertBefore(h, this.firstChild); } return h; }
    createTBody() { const b = this._doc.createElement('tbody'); this.appendChild(b); return b; }
  }
  class HTMLTableSectionElement extends HTMLElement {
    get rows() { return staticList(this._kids.filter((k) => k._tag === 'tr')); }
    insertRow(i = -1) { const r = this._doc.createElement('tr'); const rows = this.rows; if (i < 0 || i >= rows.length) this.appendChild(r); else this.insertBefore(r, rows[i]); return r; }
    deleteRow(i) { const r = this.rows[i < 0 ? this.rows.length - 1 : i]; if (r) r.remove(); }
  }
  class HTMLTableRowElement extends HTMLElement {
    get cells() { return staticList(this._kids.filter((k) => k._tag === 'td' || k._tag === 'th')); }
    get rowIndex() { const t = this.closest('table'); return t ? t.rows.indexOf(this) : -1; }
    insertCell(i = -1) { const c = this._doc.createElement('td'); const cells = this.cells; if (i < 0 || i >= cells.length) this.appendChild(c); else this.insertBefore(c, cells[i]); return c; }
    deleteCell(i) { const c = this.cells[i < 0 ? this.cells.length - 1 : i]; if (c) c.remove(); }
  }
  class HTMLTableCellElement extends HTMLElement { get cellIndex() { return this._parent ? this._parent.cells.indexOf(this) : -1; } }
  reflect(HTMLTableCellElement, [['colSpan', 'colspan', 'n'], ['rowSpan', 'rowspan', 'n'], 'headers', 'scope', 'abbr']);

  // ---- form controls
  function formOf(el) {
    const f = el.getAttribute('form');
    if (f) { const e = el._doc.getElementById(f); return e && e._tag === 'form' ? e : null; }
    return el.closest('form');
  }
  class FormControl extends HTMLElement {
    get form() { return formOf(this); }
    get labels() { return staticList(this.id ? findAll(this._doc, (e) => e._tag === 'label' && e.getAttribute('for') === this.id) : []); }
    get validity() { const v = this.checkValidity(); return { valid: v, valueMissing: !v, typeMismatch: false, patternMismatch: false, tooLong: false, tooShort: false, rangeUnderflow: false, rangeOverflow: false, stepMismatch: false, badInput: false, customError: !!this._custom }; }
    get validationMessage() { return this._custom || (this.checkValidity() ? '' : 'Please fill out this field.'); }
    get willValidate() { return !this.disabled; }
    setCustomValidity(m) { this._custom = String(m); }
    checkValidity() {
      if (this._custom) return false;
      if (this.hasAttribute('required') && !this.disabled) {
        if (this._tag === 'input' && (this.type === 'checkbox' || this.type === 'radio')) return this.checked;
        return this.value !== '';
      }
      return true;
    }
    reportValidity() { return this.checkValidity(); }
  }
  reflect(FormControl, ['name', ['disabled', 'disabled', 'b'], ['autofocus', 'autofocus', 'b'], ['required', 'required', 'b']]);
  function setValue(el, v, fromUser) {
    v = v === null || v === undefined ? '' : String(v);
    if (el._value === v) return;
    el._value = v;
    if (!fromUser && el._eid !== undefined) rec(['v', el._eid, v]);
  }
  class HTMLInputElement extends FormControl {
    get type() { const t = (this.getAttribute('type') || 'text').toLowerCase(); return /^(hidden|text|search|tel|url|email|password|date|month|week|time|datetime-local|number|range|color|checkbox|radio|file|submit|image|reset|button)$/.test(t) ? t : 'text'; }
    set type(v) { this.setAttribute('type', v); }
    get value() {
      if (this._value !== undefined) return this._value;
      const v = this.getAttribute('value');
      if (v === null) return this.type === 'checkbox' || this.type === 'radio' ? 'on' : '';
      return v;
    }
    set value(v) {
      if (this.type === 'file') { if (v === '') return; throw err('InvalidStateError', 'This input element accepts a filename, which may only be programmatically set to the empty string.'); }
      if (this.type === 'checkbox' || this.type === 'radio' || this.type === 'hidden' || this.type === 'submit' || this.type === 'button' || this.type === 'reset' || this.type === 'image') this.setAttribute('value', v);
      else setValue(this, v);
    }
    get valueAsNumber() { const n = parseFloat(this.value); return isNaN(n) ? NaN : n; }
    set valueAsNumber(n) { this.value = String(n); }
    get defaultValue() { return this.getAttribute('value') || ''; }
    set defaultValue(v) { this.setAttribute('value', v); }
    get checked() { return this._checked !== undefined ? this._checked : this.hasAttribute('checked'); }
    set checked(v) { setChecked(this, !!v); }
    get defaultChecked() { return this.hasAttribute('checked'); }
    set defaultChecked(v) { this.toggleAttribute('checked', !!v); }
    get indeterminate() { return !!this._indet; }
    set indeterminate(v) { this._indet = !!v; }
    get files() { return staticList([]); }
    get list() { const l = this.getAttribute('list'); return l ? this._doc.getElementById(l) : null; }
    select() {}
    setSelectionRange() {}
    setRangeText() {}
    get selectionStart() { return this.value.length; }
    set selectionStart(v) {}
    get selectionEnd() { return this.value.length; }
    set selectionEnd(v) {}
    stepUp(n = 1) { this.value = String((parseFloat(this.value) || 0) + n * (parseFloat(this.getAttribute('step')) || 1)); }
    stepDown(n = 1) { this.stepUp(-n); }
    showPicker() {}
  }
  reflect(HTMLInputElement, ['placeholder', 'min', 'max', 'step', 'pattern', 'accept', 'autocomplete', ['readOnly', 'readonly', 'b'], ['multiple', 'multiple', 'b'], ['maxLength', 'maxlength', 'n'], ['minLength', 'minlength', 'n'], ['size', 'size', 'n'], ['src', 'src', 'u'], 'alt', ['formAction', 'formaction', 'u'], ['formMethod', 'formmethod'], 'inputMode']);
  function setChecked(el, v, fromUser) {
    if (el.checked === v && el._checked !== undefined) return;
    el._checked = v;
    if (!fromUser && el._eid !== undefined) rec(['k', el._eid, v]);
    if (v && el.type === 'radio' && el.name) {
      const scope = el.form || el.getRootNode();
      for (const o of findAll(scope, (e) => e !== el && e._tag === 'input' && e.type === 'radio' && e.name === el.name && e.form === el.form)) {
        if (o.checked) { o._checked = false; if (o._eid !== undefined) rec(['k', o._eid, false]); }
      }
    }
  }
  class HTMLTextAreaElement extends FormControl {
    get type() { return 'textarea'; }
    get value() { return this._value !== undefined ? this._value : this.textContent; }
    set value(v) { setValue(this, v); }
    get defaultValue() { return this.textContent; }
    set defaultValue(v) { this.textContent = v; }
    get textLength() { return this.value.length; }
    select() {}
    setSelectionRange() {}
    get selectionStart() { return this.value.length; }
    set selectionStart(v) {}
    get selectionEnd() { return this.value.length; }
    set selectionEnd(v) {}
  }
  reflect(HTMLTextAreaElement, ['placeholder', ['rows', 'rows', 'n'], ['cols', 'cols', 'n'], 'wrap', ['readOnly', 'readonly', 'b'], ['maxLength', 'maxlength', 'n']]);
  class HTMLSelectElement extends FormControl {
    get type() { return this.multiple ? 'select-multiple' : 'select-one'; }
    get options() { const l = staticList(findAll(this, (e) => e._tag === 'option')); l.add = (o, b) => this.add(o, b); l.remove = (i) => this.remove(i); ObjectDefine(l, 'selectedIndex', { get: () => this.selectedIndex, set: (v) => (this.selectedIndex = v) }); return l; }
    get length() { return this.options.length; }
    item(i) { return this.options[i] || null; }
    namedItem(n) { return this.options.find((o) => o.id === n || o.getAttribute('name') === n) || null; }
    get selectedOptions() { return staticList(this.options.filter((o) => o.selected)); }
    get selectedIndex() {
      const opts = this.options;
      if (this._value !== undefined) { const i = opts.findIndex((o) => o.value === this._value); if (i >= 0) return i; }
      const s = opts.findIndex((o) => o.hasAttribute('selected'));
      return s >= 0 ? s : opts.length && !this.multiple ? 0 : -1;
    }
    set selectedIndex(i) { const o = this.options[i]; setValue(this, o ? o.value : ''); }
    get value() { const o = this.options[this.selectedIndex]; return o ? o.value : ''; }
    set value(v) { setValue(this, v); }
    add(o, before) { if (typeof before === 'number') before = this.options[before]; this.insertBefore(o, before && before._parent === this ? before : null); }
    remove(i) { if (i === undefined) return Element.prototype.remove.call(this); const o = this.options[i]; if (o) o.remove(); }
  }
  reflect(HTMLSelectElement, [['multiple', 'multiple', 'b'], ['size', 'size', 'n']]);
  class HTMLOptionElement extends HTMLElement {
    get value() { const v = this.getAttribute('value'); return v === null ? this.text : v; }
    set value(v) { this.setAttribute('value', v); }
    get text() { return this.textContent.replace(/\s+/g, ' ').trim(); }
    set text(v) { this.textContent = v; }
    get label() { return this.getAttribute('label') || this.text; }
    get selected() { const s = this.closest('select'); return s ? s.options[s.selectedIndex] === this : this.hasAttribute('selected'); }
    set selected(v) { const s = this.closest('select'); if (s && v) s.value = this.value; else this.toggleAttribute('selected', !!v); }
    get defaultSelected() { return this.hasAttribute('selected'); }
    set defaultSelected(v) { this.toggleAttribute('selected', !!v); }
    get index() { const s = this.closest('select'); return s ? s.options.indexOf(this) : 0; }
    get form() { const s = this.closest('select'); return s ? s.form : null; }
  }
  reflect(HTMLOptionElement, [['disabled', 'disabled', 'b']]);
  class HTMLButtonElement extends FormControl {
    get type() { const t = (this.getAttribute('type') || 'submit').toLowerCase(); return t === 'reset' || t === 'button' ? t : 'submit'; }
    set type(v) { this.setAttribute('type', v); }
  }
  reflect(HTMLButtonElement, ['value', ['formAction', 'formaction', 'u'], ['formMethod', 'formmethod']]);
  class HTMLFieldSetElement extends FormControl { get elements() { return staticList(findAll(this, isListed)); } }
  class HTMLOutputElement extends FormControl { get value() { return this.textContent; } set value(v) { this.textContent = v; } }
  const isListed = (e) => /^(input|select|textarea|button|fieldset|output|object)$/.test(e._tag);
  class HTMLFormElement extends HTMLElement {
    get elements() {
      const els = findAll(this._doc, (e) => isListed(e) && formOf(e) === this);
      const l = staticList(els);
      l.namedItem = (n) => els.find((e) => e.id === n || e.getAttribute('name') === n) || null;
      for (const e of els) { const n = e.getAttribute('name') || e.id; if (n && !(n in l)) l[n] = e; }
      return l;
    }
    get length() { return this.elements.length; }
    submit() { send({ op: 'submit', node: ensureId(this) }); }
    requestSubmit(submitter) {
      if (submitter && (submitter.form !== this || submitter.type !== 'submit')) throw new TypeError('The specified element is not a submit button for this form.');
      submitForm(this, submitter || null);
    }
    reset() {
      if (!dispatch(this, new Event('reset', { bubbles: true, cancelable: true }))) return;
      for (const e of this.elements) {
        if (e._tag === 'input' && (e.type === 'checkbox' || e.type === 'radio')) setChecked(e, e.hasAttribute('checked'));
        else if (e._tag === 'input' || e._tag === 'textarea' || e._tag === 'select') setValue(e, e._tag === 'textarea' ? e.textContent : e._tag === 'select' ? '' : e.getAttribute('value') || '');
      }
    }
    checkValidity() { return this.elements.every((e) => !e.checkValidity || e.checkValidity()); }
    reportValidity() { return this.checkValidity(); }
  }
  reflect(HTMLFormElement, [['action', 'action', 'u'], 'method', 'enctype', 'target', 'name', 'autocomplete', ['noValidate', 'novalidate', 'b'], 'acceptCharset']);
  // named access on forms: form.username
  function ensureId(n) { if (n._eid === undefined) return -1; return n._eid; }
  function submitForm(form, submitter) {
    if (!form.isConnected) return;
    const ev = new SubmitEvent('submit', { bubbles: true, cancelable: true, submitter });
    if (!dispatch(form, ev)) return false;
    // javascript: actions run in the page
    const action = (submitter && submitter.getAttribute('formaction')) || form.getAttribute('action') || '';
    if (/^\s*javascript:/i.test(action)) { runJavascriptURL(action); return false; }
    send({ op: 'submit', node: ensureId(submitter || form) });
    return true;
  }

  const TAGS = {
    a: HTMLAnchorElement, area: HTMLAreaElement, img: HTMLImageElement, script: HTMLScriptElement, link: HTMLLinkElement, style: HTMLStyleElement, meta: HTMLMetaElement,
    template: HTMLTemplateElement, iframe: HTMLIFrameElement, canvas: HTMLCanvasElement, video: HTMLVideoElement, audio: HTMLAudioElement, details: HTMLDetailsElement,
    dialog: HTMLDialogElement, label: HTMLLabelElement, table: HTMLTableElement, thead: HTMLTableSectionElement, tbody: HTMLTableSectionElement, tfoot: HTMLTableSectionElement,
    tr: HTMLTableRowElement, td: HTMLTableCellElement, th: HTMLTableCellElement, input: HTMLInputElement, textarea: HTMLTextAreaElement, select: HTMLSelectElement,
    option: HTMLOptionElement, button: HTMLButtonElement, fieldset: HTMLFieldSetElement, output: HTMLOutputElement, form: HTMLFormElement,
  };
  const SIMPLE = 'div span p h1 h2 h3 h4 h5 h6 ul ol li dl dt dd pre br hr body head html title blockquote q em strong b i u s small sub sup code nav header footer main section article aside figure figcaption picture source track embed object param map col colgroup caption legend optgroup progress meter time data abbr address cite dfn kbd mark ruby samp var wbr bdi bdo del ins slot noscript base menu summary'.split(' ');
  const IFACE = { div: 'HTMLDivElement', span: 'HTMLSpanElement', p: 'HTMLParagraphElement', ul: 'HTMLUListElement', ol: 'HTMLOListElement', li: 'HTMLLIElement', dl: 'HTMLDListElement', pre: 'HTMLPreElement', br: 'HTMLBRElement', hr: 'HTMLHRElement', body: 'HTMLBodyElement', head: 'HTMLHeadElement', html: 'HTMLHtmlElement', title: 'HTMLTitleElement', blockquote: 'HTMLQuoteElement', q: 'HTMLQuoteElement', h1: 'HTMLHeadingElement', picture: 'HTMLPictureElement', source: 'HTMLSourceElement', progress: 'HTMLProgressElement', meter: 'HTMLMeterElement', time: 'HTMLTimeElement', slot: 'HTMLSlotElement', base: 'HTMLBaseElement', legend: 'HTMLLegendElement', optgroup: 'HTMLOptGroupElement', caption: 'HTMLTableCaptionElement', col: 'HTMLTableColElement', embed: 'HTMLEmbedElement', object: 'HTMLObjectElement', ins: 'HTMLModElement', del: 'HTMLModElement', data: 'HTMLDataElement', map: 'HTMLMapElement', menu: 'HTMLMenuElement' };
  const ifaceClasses = {};
  for (const t of SIMPLE) {
    const name = IFACE[t] || (/^h[1-6]$/.test(t) ? 'HTMLHeadingElement' : null);
    if (!name) continue;
    if (!ifaceClasses[name]) ifaceClasses[name] = { [name]: class extends HTMLElement {} }[name];
    TAGS[t] = ifaceClasses[name];
  }
  reflect(TAGS.title, [['text', 'text']]);
  ObjectDefine(TAGS.title.prototype, 'text', { get() { return this.textContent; }, set(v) { this.textContent = v; } });
  reflect(TAGS.base, [['href', 'href', 'u'], 'target']);
  reflect(TAGS.progress, [['value', 'value', 'n'], ['max', 'max', 'n']]);
  reflect(TAGS.source, [['src', 'src', 'u'], 'srcset', 'type', 'media', 'sizes']);
  reflect(TAGS.ol, [['start', 'start', 'n'], ['reversed', 'reversed', 'b'], 'type']);
  reflect(TAGS.li, [['value', 'value', 'n']]);

  // attribute-driven side effects
  function attrChanged(el, name, old, v) {
    if (el._tag === 'img' && name === 'src' && el.isConnected && v) { el._done = false; imgPending.add(el); }
    if (el._tag === 'script' && name === 'src' && el.isConnected && v && !el._started && !el._noexec) startScript(el);
    if (el._tag === 'input' && name === 'value' && el._value === undefined) {}
  }

  // ------------------------------------------------------------ selectors (Selectors Level 4 subset)
  const selCache = new MapC();
  function compileSelector(text, scope) {
    text = String(text);
    let m = selCache.get(text);
    if (!m) {
      m = parseSelectorList(text);
      if (selCache.size > 500) selCache.clear();
      selCache.set(text, m);
    }
    return (el) => m.some((complex) => matchComplex(el, complex, complex.length - 1, scope));
  }
  function parseSelectorList(text) {
    const p = { s: text, i: 0 };
    const list = parseList(p);
    skipWs(p);
    if (p.i < p.s.length || !list.length) throw err('SyntaxError', "'" + text + "' is not a valid selector.");
    return list;
  }
  function skipWs(p) { while (p.i < p.s.length && /[\s]/.test(p.s[p.i])) p.i++; }
  function parseList(p) {
    const out = [];
    for (;;) {
      skipWs(p);
      const c = parseComplex(p);
      if (!c) break;
      out.push(c);
      skipWs(p);
      if (p.s[p.i] === ',') { p.i++; continue; }
      break;
    }
    return out;
  }
  function parseComplex(p) {
    // [[combinator, compound], ...] where the first combinator is ''
    const out = [];
    let comb = '';
    for (;;) {
      const had = p.i;
      skipWs(p);
      const ws = p.i > had;
      const ch = p.s[p.i];
      if (ch === '>' || ch === '+' || ch === '~') {
        if (!out.length && !p.relative) throw err('SyntaxError', 'Invalid selector');
        comb = ch;
        p.i++;
        skipWs(p);
      } else if (ws && out.length) comb = ' ';
      const c = parseCompound(p);
      if (!c) {
        if (comb && comb !== ' ' && out.length) throw err('SyntaxError', 'Invalid selector');
        if (comb && comb !== ' ' && !out.length && p.relative) { out.push([comb, [{ t: 'scope' }]]); }
        break;
      }
      out.push([out.length ? comb || ' ' : comb, c]);
      comb = '';
    }
    return out.length ? out : null;
  }
  const identRe = /^(?:--|-?(?:[_a-zA-Z -￿]|\\.))(?:[_a-zA-Z0-9 -￿-]|\\.)*/;
  function ident(p) {
    const m = identRe.exec(p.s.slice(p.i));
    if (!m) return null;
    p.i += m[0].length;
    return m[0].replace(/\\(.)/g, '$1');
  }
  function parseCompound(p) {
    const parts = [];
    for (;;) {
      const ch = p.s[p.i];
      if (ch === '*') { p.i++; parts.push({ t: 'any' }); }
      else if (ch === '#') { p.i++; const n = ident(p); if (n === null) throw err('SyntaxError', 'Invalid selector'); parts.push({ t: 'id', v: n }); }
      else if (ch === '.') { p.i++; const n = ident(p); if (n === null) throw err('SyntaxError', 'Invalid selector'); parts.push({ t: 'class', v: n }); }
      else if (ch === '[') {
        p.i++;
        skipWs(p);
        const name = ident(p);
        if (!name) throw err('SyntaxError', 'Invalid selector');
        skipWs(p);
        let op = '', val = '', flag = '';
        const m = /^([~|^$*]?=)/.exec(p.s.slice(p.i));
        if (m) {
          op = m[1];
          p.i += op.length;
          skipWs(p);
          const q = p.s[p.i];
          if (q === '"' || q === "'") {
            const end = p.s.indexOf(q, p.i + 1);
            if (end < 0) throw err('SyntaxError', 'Invalid selector');
            val = p.s.slice(p.i + 1, end).replace(/\\(.)/g, '$1');
            p.i = end + 1;
          } else {
            val = ident(p);
            if (val === null) { const n = /^-?\d+(\.\d+)?/.exec(p.s.slice(p.i)); if (!n) throw err('SyntaxError', 'Invalid selector'); val = n[0]; p.i += val.length; }
          }
          skipWs(p);
          if (/[is]/i.test(p.s[p.i] || '') && /[\s\]]/.test(p.s[p.i + 1] || '')) { flag = p.s[p.i].toLowerCase(); p.i++; skipWs(p); }
        }
        if (p.s[p.i] !== ']') throw err('SyntaxError', 'Invalid selector');
        p.i++;
        parts.push({ t: 'attr', n: name.toLowerCase(), op, v: val, i: flag === 'i' });
      } else if (ch === ':') {
        p.i++;
        if (p.s[p.i] === ':') { p.i++; ident(p); parts.push({ t: 'never' }); if (p.s[p.i] === '(') skipParens(p); continue; }
        const name = (ident(p) || '').toLowerCase();
        if (!name) throw err('SyntaxError', 'Invalid selector');
        if (p.s[p.i] === '(') {
          p.i++;
          if (/^(not|is|where|matches|-webkit-any|has)$/.test(name)) {
            const sub = { s: p.s, i: p.i, relative: name === 'has' };
            const list = parseList(sub);
            p.i = sub.i;
            skipWs(p);
            if (p.s[p.i] !== ')') throw err('SyntaxError', 'Invalid selector');
            p.i++;
            parts.push({ t: name === 'not' ? 'not' : name === 'has' ? 'has' : 'is', list });
          } else {
            const start = p.i;
            skipParens(p, true);
            const arg = p.s.slice(start, p.i - 1).trim();
            if (/^nth-(last-)?(child|of-type)$/.test(name)) {
              const [ab, of] = arg.split(/\s+of\s+/i);
              parts.push({ t: name, ab: parseNth(ab), of: of ? parseSelectorList(of) : null });
            } else if (name === 'lang') parts.push({ t: 'lang', v: arg.toLowerCase() });
            else if (name === 'dir') parts.push({ t: 'dir', v: arg.toLowerCase() });
            else parts.push({ t: 'never' });
          }
        } else parts.push({ t: 'pseudo', v: name });
      } else if (identRe.test(p.s.slice(p.i)) && !parts.length) {
        parts.push({ t: 'tag', v: ident(p).toLowerCase() });
      } else break;
    }
    return parts.length ? parts : null;
  }
  function skipParens(p, inside) {
    let depth = inside ? 1 : 0;
    if (!inside) { p.i++; depth = 1; }
    while (p.i < p.s.length && depth) { if (p.s[p.i] === '(') depth++; else if (p.s[p.i] === ')') depth--; p.i++; }
  }
  function parseNth(s) {
    s = s.replace(/\s+/g, '').toLowerCase();
    if (s === 'odd') return [2, 1];
    if (s === 'even') return [2, 0];
    const m = /^([+-]?\d*)?n([+-]\d+)?$/.exec(s);
    if (m) { const a = m[1] === '' || m[1] === '+' || m[1] === undefined ? 1 : m[1] === '-' ? -1 : +m[1]; return [a, m[2] ? +m[2] : 0]; }
    if (/^[+-]?\d+$/.test(s)) return [0, +s];
    throw err('SyntaxError', 'Invalid :nth- argument');
  }
  function nthMatch([a, b], pos) {
    if (a === 0) return pos === b;
    return (pos - b) / a >= 0 && (pos - b) % a === 0;
  }
  function matchComplex(el, cx, i, scope) {
    if (!matchCompound(el, cx[i][1], scope)) return false;
    if (i === 0) return true;
    const comb = cx[i][0];
    if (comb === '>') { const p = el._parent; return !!p && p.nodeType === 1 && matchComplex(p, cx, i - 1, scope); }
    if (comb === ' ') { for (let p = el._parent; p && p.nodeType === 1; p = p._parent) if (matchComplex(p, cx, i - 1, scope)) return true; return false; }
    if (comb === '+') { const s = siblingEl(el, -1); return !!s && matchComplex(s, cx, i - 1, scope); }
    if (comb === '~') { for (let s = siblingEl(el, -1); s; s = siblingEl(s, -1)) if (matchComplex(s, cx, i - 1, scope)) return true; return false; }
    return false;
  }
  function elIndex(el, ofType, last, of) {
    const p = el._parent;
    if (!p) return 1;
    const sibs = p._kids.filter((k) => k.nodeType === 1 && (!ofType || k._tag === el._tag) && (!of || of.some((c) => matchComplex(k, c, c.length - 1, null))));
    const i = sibs.indexOf(el);
    return last ? sibs.length - i : i + 1;
  }
  function matchCompound(el, parts, scope) {
    for (const s of parts) {
      switch (s.t) {
        case 'any': break;
        case 'tag': if (el._tag !== s.v && el._tag.toLowerCase() !== s.v) return false; break;
        case 'id': if (el._attrs.get('id') !== s.v) return false; break;
        case 'class': if (!(' ' + (el._attrs.get('class') || '').replace(/[\t\n\f\r]/g, ' ') + ' ').includes(' ' + s.v + ' ')) return false; break;
        case 'attr': {
          let v = el._attrs.get(s.n);
          if (v === undefined) return false;
          let w = s.v;
          if (s.i) { v = v.toLowerCase(); w = w.toLowerCase(); }
          switch (s.op) {
            case '': break;
            case '=': if (v !== w) return false; break;
            case '~=': if (!v.split(/\s+/).includes(w)) return false; break;
            case '|=': if (v !== w && !v.startsWith(w + '-')) return false; break;
            case '^=': if (!w || !v.startsWith(w)) return false; break;
            case '$=': if (!w || !v.endsWith(w)) return false; break;
            case '*=': if (!w || !v.includes(w)) return false; break;
          }
          break;
        }
        case 'not': if (s.list.some((c) => matchComplex(el, c, c.length - 1, scope))) return false; break;
        case 'is': if (!s.list.some((c) => matchComplex(el, c, c.length - 1, scope))) return false; break;
        case 'has': {
          const ok = s.list.some((c) => {
            const first = c[0][0] || ' ';
            const cands = first === '+' || first === '~' ? (first === '+' ? [siblingEl(el, 1)].filter(Boolean) : el._parent ? el._parent._kids.filter((k, i, a) => k.nodeType === 1 && i > a.indexOf(el)) : []) : first === '>' ? el._kids.filter((k) => k.nodeType === 1) : findAll(el, () => true);
            const cc = c.map((x, i) => (i === 0 ? ['', x[1]] : x));
            return cands.some((k) => findAll({ _kids: [k] }, () => true).some((d) => matchComplex(d, cc, cc.length - 1, scope)));
          });
          if (!ok) return false;
          break;
        }
        case 'nth-child': if (!nthMatch(s.ab, elIndex(el, false, false, s.of))) return false; break;
        case 'nth-last-child': if (!nthMatch(s.ab, elIndex(el, false, true, s.of))) return false; break;
        case 'nth-of-type': if (!nthMatch(s.ab, elIndex(el, true, false))) return false; break;
        case 'nth-last-of-type': if (!nthMatch(s.ab, elIndex(el, true, true))) return false; break;
        case 'lang': { const l = el.closest('[lang]'); if (!l || !(l.getAttribute('lang').toLowerCase() + '-').startsWith(s.v + '-')) return false; break; }
        case 'dir': if ((el.closest('[dir]') ? el.closest('[dir]').getAttribute('dir') : 'ltr').toLowerCase() !== s.v) return false; break;
        case 'never': return false;
        case 'pseudo':
          if (!matchPseudo(el, s.v, scope)) return false;
          break;
      }
    }
    return true;
  }
  function matchPseudo(el, name, scope) {
    switch (name) {
      case 'first-child': return elIndex(el, false, false) === 1;
      case 'last-child': return elIndex(el, false, true) === 1;
      case 'only-child': return elIndex(el, false, false) === 1 && elIndex(el, false, true) === 1;
      case 'first-of-type': return elIndex(el, true, false) === 1;
      case 'last-of-type': return elIndex(el, true, true) === 1;
      case 'only-of-type': return elIndex(el, true, false) === 1 && elIndex(el, true, true) === 1;
      case 'root': return el._parent && el._parent.nodeType === 9;
      case 'scope': return scope && scope.nodeType === 1 ? el === scope : el._parent && el._parent.nodeType === 9;
      case 'empty': return !el._kids.some((k) => k.nodeType === 1 || ((k.nodeType === 3 || k.nodeType === 4) && k._data !== ''));
      case 'link': case 'any-link': return (el._tag === 'a' || el._tag === 'area') && el.hasAttribute('href');
      case 'visited': case 'hover': case 'active': case 'focus-visible': case 'target': case 'fullscreen': case 'modal': case 'autofill': case 'user-invalid': return false;
      case 'focus': return el === focused;
      case 'focus-within': return !!focused && el.contains(focused);
      case 'checked': return (el._tag === 'input' && (el.type === 'checkbox' || el.type === 'radio') && el.checked) || (el._tag === 'option' && el.selected);
      case 'indeterminate': return !!el._indet;
      case 'disabled': return isListed(el) && el.hasAttribute('disabled');
      case 'enabled': return isListed(el) && !el.hasAttribute('disabled');
      case 'required': return isListed(el) && el.hasAttribute('required');
      case 'optional': return isListed(el) && !el.hasAttribute('required');
      case 'read-only': return !((el._tag === 'input' || el._tag === 'textarea') && !el.hasAttribute('readonly')) && !el.hasAttribute('contenteditable');
      case 'read-write': return ((el._tag === 'input' || el._tag === 'textarea') && !el.hasAttribute('readonly')) || el.hasAttribute('contenteditable');
      case 'placeholder-shown': return (el._tag === 'input' || el._tag === 'textarea') && el.hasAttribute('placeholder') && el.value === '';
      case 'valid': return !el.checkValidity || el.checkValidity();
      case 'invalid': return !!el.checkValidity && !el.checkValidity();
      case 'defined': return true;
      case 'default': return (el._tag === 'option' && el.hasAttribute('selected')) || (el._tag === 'input' && el.hasAttribute('checked'));
      case 'open': return el.hasAttribute('open');
      default: throw err('SyntaxError', "':" + name + "' is not a valid selector.");
    }
  }

  // ------------------------------------------------------------ HTML serialisation and parsing
  const escText = (s) => s.replace(/&/g, '&amp;').replace(/ /g, '&nbsp;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
  const escAttr = (s) => s.replace(/&/g, '&amp;').replace(/ /g, '&nbsp;').replace(/"/g, '&quot;');
  function serialize(n, parent) {
    switch (n.nodeType) {
      case 1: {
        let s = '<' + n._tag;
        for (const [k, v] of n._attrs) s += ' ' + k + '="' + escAttr(v) + '"';
        s += '>';
        if (n._ns === HTML_NS && VOID.has(n._tag)) return s;
        const kids = n._tag === 'template' ? n.content._kids : n._kids;
        for (const c of kids) s += serialize(c, n);
        return s + '</' + n._tag + '>';
      }
      case 3: return parent && parent.nodeType === 1 && (RAW.has(parent._tag) || (parent._tag === 'noscript' && scriptingOn)) ? n._data : escText(n._data);
      case 4: return '<![CDATA[' + n._data + ']]>';
      case 8: return '<!--' + n._data + '-->';
      case 10: return '<!DOCTYPE ' + n.name + '>';
      case 9: case 11: return n._kids.map((c) => serialize(c, n)).join('');
    }
    return '';
  }
  const scriptingOn = true;
  // build JS nodes from the engine's fragment parser output
  function parseFragment(html, ctx) {
    const doc = document;
    const frag = doc.createDocumentFragment();
    let tree;
    try {
      tree = JSONparse(host.parse(html, ctx || 'body'));
    } catch (e) {
      tree = [];
    }
    for (const t of tree) frag.appendChild(buildPlain(t, doc, true));
    return frag;
  }
  function buildPlain(t, doc, noexec) {
    if (t[0] === 3) return doc.createTextNode(t[1]);
    if (t[0] === 8) return doc.createComment(t[1]);
    const inSvg = t[1] === 'svg';
    const e = doc._make(t[1], inSvg ? SVG_NS : HTML_NS);
    for (const [k, v] of t[2]) e._attrs.set(k, v);
    if (noexec && t[1] === 'script') e._noexec = true;
    const target = t[1] === 'template' ? e.content : e;
    for (const c of t[3]) {
      const k = buildPlain(c, doc, noexec);
      if (inSvg && k.nodeType === 1) k._ns = SVG_NS;
      target._kids.push(k);
      k._parent = target;
    }
    return e;
  }
  function innerText(el) {
    let s = '';
    const block = /^(address|article|aside|blockquote|details|dialog|dd|div|dl|dt|fieldset|figcaption|figure|footer|form|h[1-6]|header|hr|li|main|nav|ol|p|pre|section|table|tr|ul|summary)$/;
    const walk = (n, pre) => {
      for (const c of n._kids) {
        if (c.nodeType === 3) s += pre ? c._data : c._data.replace(/\s+/g, ' ');
        else if (c.nodeType === 1) {
          if (/^(script|style|template|head|noscript)$/.test(c._tag) || c.hasAttribute('hidden')) continue;
          if (c._tag === 'br') { s += '\n'; continue; }
          const b = block.test(c._tag);
          if (b && s && !s.endsWith('\n')) s += '\n';
          walk(c, pre || c._tag === 'pre' || c._tag === 'textarea');
          if (b && !s.endsWith('\n')) s += '\n';
          if (c._tag === 'td' || c._tag === 'th') s += '\t';
        }
      }
    };
    walk(el, false);
    return s.replace(/[ \t]*\n[ \t]*/g, '\n').replace(/\n{3,}/g, '\n\n').replace(/^\n+|\n+$/g, '').replace(/ {2,}/g, ' ');
  }

  // ------------------------------------------------------------ Document
  class Document extends Node {
    constructor() {
      super();
      this._doc = this;
    }
    get nodeType() { return 9; }
    get nodeName() { return '#document'; }
    get documentElement() { return this._kids.find((k) => k.nodeType === 1) || null; }
    get head() { const h = this.documentElement; return h ? h._kids.find((k) => k._tag === 'head') || null : null; }
    get body() { const h = this.documentElement; return h ? h._kids.find((k) => k._tag === 'body' || k._tag === 'frameset') || null : null; }
    set body(b) { const h = this.documentElement; const old = this.body; if (old) h.replaceChild(b, old); else h.appendChild(b); }
    get doctype() { return this._kids.find((k) => k.nodeType === 10) || null; }
    get title() {
      const t = findFirst(this, (e) => e._tag === 'title');
      return t ? t.textContent.replace(/[\t\n\f\r ]+/g, ' ').trim() : '';
    }
    set title(v) {
      let t = findFirst(this, (e) => e._tag === 'title');
      if (!t) { if (!this.head) return; t = this.createElement('title'); this.head.appendChild(t); }
      t.textContent = v;
    }
    get URL() { return this === document ? docURL : 'about:blank'; }
    get documentURI() { return this.URL; }
    get baseURI() { const b = findFirst(this, (e) => e._tag === 'base' && e.hasAttribute('href')); return b ? resolveURL(b.getAttribute('href'), docURL) : docURL; }
    get location() { return this === document ? location : null; }
    set location(v) { location.href = v; }
    get domain() { try { return new URL(docURL).hostname; } catch (e) { return ''; } }
    set domain(v) {}
    get referrer() { return referrer; }
    get cookie() { return this === document ? cookieString() : ''; }
    set cookie(v) { if (this === document) setCookie(String(v)); }
    get readyState() { return this === document ? readyState : 'complete'; }
    get defaultView() { return this === document ? win : null; }
    get characterSet() { return 'UTF-8'; }
    get charset() { return 'UTF-8'; }
    get inputEncoding() { return 'UTF-8'; }
    get contentType() { return 'text/html'; }
    get compatMode() { return this.doctype ? 'CSS1Compat' : 'BackCompat'; }
    get visibilityState() { return 'visible'; }
    get hidden() { return false; }
    get hasStorageAccess() { return () => PromiseC.resolve(true); }
    get activeElement() { return focused && focused.isConnected ? focused : this.body; }
    get scrollingElement() { return this.documentElement; }
    get forms() { return liveCollection(() => findAll(this, (e) => e._tag === 'form')); }
    get images() { return liveCollection(() => findAll(this, (e) => e._tag === 'img')); }
    get links() { return liveCollection(() => findAll(this, (e) => (e._tag === 'a' || e._tag === 'area') && e.hasAttribute('href'))); }
    get scripts() { return liveCollection(() => findAll(this, (e) => e._tag === 'script')); }
    get anchors() { return liveCollection(() => findAll(this, (e) => e._tag === 'a' && e.hasAttribute('name'))); }
    get embeds() { return liveCollection(() => findAll(this, (e) => e._tag === 'embed')); }
    get plugins() { return this.embeds; }
    get all() { return liveCollection(() => findAll(this, () => true)); }
    get currentScript() { return currentScript; }
    get fonts() { return fontFaceSet; }
    get implementation() { return implementation; }
    get styleSheets() { return staticList([]); }
    get fullscreenElement() { return null; }
    get fullscreenEnabled() { return false; }
    get pointerLockElement() { return null; }
    get designMode() { return 'off'; }
    set designMode(v) {}
    get dir() { return this.documentElement ? this.documentElement.getAttribute('dir') || '' : ''; }
    get lastModified() { return new Date().toLocaleString('en-US'); }
    _make(tag, ns) {
      tag = String(tag);
      let el;
      if (ns === SVG_NS) el = tag === 'svg' ? new SVGSVGElement(tag, SVG_NS) : new SVGElement(tag, SVG_NS);
      else {
        const lt = tag.toLowerCase();
        const C = TAGS[lt] || (SIMPLE.includes(lt) || lt.includes('-') ? HTMLElement : HTMLUnknownElement);
        el = new C(lt, HTML_NS);
        const ce = customElementDefs.get(lt);
        if (ce) upgradeLater(el, ce);
      }
      el._doc = this;
      return el;
    }
    createElement(tag, opts) {
      tag = String(tag);
      if (!/^[A-Za-z][^\s\/>"'=\x00]*$/.test(tag)) throw err('InvalidCharacterError', "The tag name provided ('" + tag + "') is not a valid name.");
      const el = this._make(tag.toLowerCase(), HTML_NS);
      if (opts && opts.is) el.setAttribute('is', opts.is);
      return el;
    }
    createElementNS(ns, tag) {
      tag = String(tag);
      const local = tag.includes(':') ? tag.split(':').pop() : tag;
      if (ns === HTML_NS || !ns) return this.createElement(local);
      return this._make(local, ns === SVG_NS ? SVG_NS : ns);
    }
    createTextNode(t) { const n = new Text(String(t)); n._doc = this; return n; }
    createComment(t) { const n = new Comment(String(t)); n._doc = this; return n; }
    createCDATASection(t) { const n = new CDATASection(String(t)); n._doc = this; return n; }
    createDocumentFragment() { const f = new DocumentFragment(); f._doc = this; return f; }
    createAttribute(n) { return { name: n, value: '' }; }
    createEvent(kind) {
      const C = { mouseevent: MouseEvent, mouseevents: MouseEvent, customevent: CustomEvent, keyboardevent: KeyboardEvent, uievent: UIEvent, uievents: UIEvent, focusevent: FocusEvent, htmlevents: Event, event: Event, events: Event }[String(kind).toLowerCase()];
      if (!C) throw err('NotSupportedError', 'The provided event type is invalid.');
      return new C('');
    }
    createRange() { return new Range(); }
    createTreeWalker(root, what = 0xffffffff, filter = null) { return new TreeWalker(root, what, filter); }
    createNodeIterator(root, what = 0xffffffff, filter = null) { const w = new TreeWalker(root, what, filter); w.referenceNode = root; return { nextNode: () => w.nextNode(), previousNode: () => w.previousNode(), detach() {} }; }
    importNode(n, deep) { const c = n.cloneNode(deep); adopt(c, this); return c; }
    adoptNode(n) { if (n._parent) n._parent.removeChild(n); adopt(n, this); return n; }
    getElementById(id) { id = String(id); return findFirst(this, (e) => e._attrs.get('id') === id); }
    getSelection() { return selection; }
    hasFocus() { return true; }
    elementFromPoint(x, y) {
      const dx = x + viewport.sx, dy = y + viewport.sy;
      let best = null, area = Infinity;
      for (const [id, r] of rects) {
        if (dx >= r[0] && dx < r[0] + r[2] && dy >= r[1] && dy < r[1] + r[3] && r[2] * r[3] <= area) { const n = byId.get(id); if (n && n.isConnected) { best = n; area = r[2] * r[3]; } }
      }
      return best;
    }
    elementsFromPoint(x, y) { const e = this.elementFromPoint(x, y); const out = []; for (let n = e; n && n.nodeType === 1; n = n._parent) out.push(n); return out; }
    caretRangeFromPoint() { return null; }
    write(...parts) { documentWrite(parts.join('')); }
    writeln(...parts) { documentWrite(parts.join('') + '\n'); }
    open() { return this; }
    close() {}
    execCommand() { return false; }
    queryCommandSupported() { return false; }
    exitFullscreen() { return PromiseC.resolve(); }
    exitPointerLock() {}
    startViewTransition(cb) { const p = PromiseC.resolve().then(() => cb && cb()); return { finished: p, ready: p, updateCallbackDone: p, skipTransition() {} }; }
  }
  mixin(Document, ParentNode);
  defineHandlers(Document.prototype, EVENT_NAMES.concat(['readystatechange', 'visibilitychange', 'selectionchange']));
  class XMLDocument extends Document {}
  const implementation = {
    createHTMLDocument(title) {
      const d = new Document();
      d._other = true;
      const html = d._make('html');
      const head = d._make('head');
      const body = d._make('body');
      d.appendChild(new DocumentType('html'));
      d.appendChild(html);
      html.appendChild(head);
      html.appendChild(body);
      if (title !== undefined) d.title = title;
      return d;
    },
    createDocument() { return this.createHTMLDocument(); },
    createDocumentType(n) { return new DocumentType(n); },
    hasFeature() { return true; },
  };
  class DOMParser {
    parseFromString(text, type) {
      const d = new Document();
      d._other = true;
      let tree = [];
      try { tree = JSONparse(host.parse(String(text), '#document')); } catch (e) {}
      for (const t of tree) {
        if (t[0] === 1) d.appendChild(buildPlain(t, d, true));
        else if (t[0] === 8) d.appendChild(d.createComment(t[1]));
      }
      if (!d.documentElement) d.appendChild(d._make('html'));
      return d;
    }
  }
  class XMLSerializer { serializeToString(n) { return serialize(n, null); } }
  class TreeWalker {
    constructor(root, what, filter) { this.root = root; this.whatToShow = what; this.filter = filter; this.currentNode = root; }
    _ok(n) {
      const bit = 1 << (n.nodeType - 1);
      if (!(this.whatToShow & bit)) return 3;
      if (!this.filter) return 1;
      const r = typeof this.filter === 'function' ? this.filter(n) : this.filter.acceptNode(n);
      return r;
    }
    _order() { const out = []; const walk = (n) => { for (const c of n._kids) { out.push(c); walk(c); } }; walk(this.root); return out; }
    nextNode() { const o = this._order(); for (let i = o.indexOf(this.currentNode) + 1; i < o.length; i++) if (this._ok(o[i]) === 1) return (this.currentNode = o[i]); return null; }
    previousNode() { const o = this._order(); for (let i = o.indexOf(this.currentNode) - 1; i >= 0; i--) if (this._ok(o[i]) === 1) return (this.currentNode = o[i]); return null; }
    parentNode() { for (let n = this.currentNode._parent; n && n !== this.root._parent; n = n._parent) if (this._ok(n) === 1) return (this.currentNode = n); return null; }
    firstChild() { const c = this.currentNode._kids.find((k) => this._ok(k) === 1); return c ? (this.currentNode = c) : null; }
    lastChild() { const k = this.currentNode._kids.filter((x) => this._ok(x) === 1); return k.length ? (this.currentNode = k[k.length - 1]) : null; }
    nextSibling() { let n = this.currentNode.nextSibling; while (n && this._ok(n) !== 1) n = n.nextSibling; return n ? (this.currentNode = n) : null; }
    previousSibling() { let n = this.currentNode.previousSibling; while (n && this._ok(n) !== 1) n = n.previousSibling; return n ? (this.currentNode = n) : null; }
  }
  const NodeFilter = { FILTER_ACCEPT: 1, FILTER_REJECT: 2, FILTER_SKIP: 3, SHOW_ALL: 0xffffffff, SHOW_ELEMENT: 1, SHOW_ATTRIBUTE: 2, SHOW_TEXT: 4, SHOW_CDATA_SECTION: 8, SHOW_PROCESSING_INSTRUCTION: 64, SHOW_COMMENT: 128, SHOW_DOCUMENT: 256, SHOW_DOCUMENT_TYPE: 512, SHOW_DOCUMENT_FRAGMENT: 1024 };
  class Range {
    constructor() { this.startContainer = document; this.startOffset = 0; this.endContainer = document; this.endOffset = 0; this.collapsed = true; }
    setStart(n, o) { this.startContainer = n; this.startOffset = o; }
    setEnd(n, o) { this.endContainer = n; this.endOffset = o; this.collapsed = false; }
    setStartBefore(n) {} setStartAfter(n) {} setEndBefore(n) {} setEndAfter(n) {}
    selectNode(n) { this.startContainer = this.endContainer = n; }
    selectNodeContents(n) { this.startContainer = this.endContainer = n; }
    collapse() { this.collapsed = true; }
    get commonAncestorContainer() { return this.startContainer; }
    cloneRange() { const r = new Range(); Object.assign(r, this); return r; }
    createContextualFragment(html) { return parseFragment(String(html), this.startContainer && this.startContainer.nodeType === 1 ? this.startContainer._tag : 'body'); }
    getBoundingClientRect() { return new DOMRect(0, 0, 0, 0); }
    getClientRects() { return []; }
    deleteContents() {}
    toString() { return ''; }
    detach() {}
  }
  const selection = { rangeCount: 0, isCollapsed: true, type: 'None', anchorNode: null, focusNode: null, getRangeAt() { throw err('IndexSizeError', 'No range'); }, removeAllRanges() {}, addRange() {}, collapse() {}, empty() {}, selectAllChildren() {}, toString() { return ''; }, containsNode() { return false; } };
  class DOMRect {
    constructor(x = 0, y = 0, w = 0, h = 0) { this.x = x; this.y = y; this.width = w; this.height = h; }
    get left() { return Math.min(this.x, this.x + this.width); }
    get top() { return Math.min(this.y, this.y + this.height); }
    get right() { return Math.max(this.x, this.x + this.width); }
    get bottom() { return Math.max(this.y, this.y + this.height); }
    toJSON() { return { x: this.x, y: this.y, width: this.width, height: this.height, left: this.left, top: this.top, right: this.right, bottom: this.bottom }; }
  }
  const fontFaceSet = { ready: PromiseC.resolve(), status: 'loaded', check: () => true, load: () => PromiseC.resolve([]), add() {}, delete() {}, forEach() {}, addEventListener() {}, removeEventListener() {} };
  class FontFace { constructor(f) { this.family = f; this.status = 'loaded'; this.loaded = PromiseC.resolve(this); } load() { return PromiseC.resolve(this); } }

  // ------------------------------------------------------------ MutationObserver
  class MutationRecord {
    constructor(type, target, o) {
      this.type = type; this.target = target;
      this.addedNodes = staticList(o.addedNodes || []); this.removedNodes = staticList(o.removedNodes || []);
      this.previousSibling = o.previousSibling || null; this.nextSibling = o.nextSibling || null;
      this.attributeName = o.attributeName || null; this.attributeNamespace = null; this.oldValue = o.oldValue === undefined ? null : o.oldValue;
    }
  }
  let moScheduled = false;
  function queueMO(target, type, o) {
    if (!MO.length) return;
    for (const reg of MO) {
      const opt = reg.opts;
      let hit = false;
      for (let n = target; n; n = n._parent) {
        if (n === reg.target && (n === target || opt.subtree)) { hit = true; break; }
      }
      if (!hit) continue;
      if (type === 'childList' && !opt.childList) continue;
      if (type === 'attributes' && !(opt.attributes || opt.attributeFilter || opt.attributeOldValue)) continue;
      if (type === 'attributes' && opt.attributeFilter && !opt.attributeFilter.includes(o.attributeName)) continue;
      if (type === 'characterData' && !(opt.characterData || opt.characterDataOldValue)) continue;
      const rec = new MutationRecord(type, target, o);
      if (!(opt.attributeOldValue || opt.characterDataOldValue)) rec.oldValue = null;
      reg.mo._records.push(rec);
      if (!moScheduled) {
        moScheduled = true;
        PromiseC.resolve().then(deliverMO);
      }
    }
  }
  function deliverMO() {
    moScheduled = false;
    const observers = new SetC(MO.map((r) => r.mo));
    for (const mo of observers) {
      const recs = mo.takeRecords();
      if (recs.length) { try { mo._cb.call(mo, recs, mo); } catch (e) { reportError(e, 'MutationObserver'); } }
    }
  }
  class MutationObserver {
    constructor(cb) { if (typeof cb !== 'function') throw new TypeError('MutationObserver callback must be a function'); this._cb = cb; this._records = []; }
    observe(target, opts = {}) {
      if (!(target instanceof Node)) throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.");
      opts = Object.assign({}, opts);
      if (opts.attributeOldValue || opts.attributeFilter) opts.attributes = opts.attributes !== false;
      if (opts.characterDataOldValue) opts.characterData = opts.characterData !== false;
      const i = MO.findIndex((r) => r.mo === this && r.target === target);
      if (i >= 0) MO.splice(i, 1);
      MO.push({ mo: this, target, opts });
    }
    disconnect() { for (let i = MO.length - 1; i >= 0; i--) if (MO[i].mo === this) MO.splice(i, 1); this._records = []; }
    takeRecords() { const r = this._records; this._records = []; return r; }
  }
  // Resize/Intersection observers report once from the last layout
  class ResizeObserver {
    constructor(cb) { this._cb = cb; this._t = new SetC(); }
    observe(t) { this._t.add(t); layoutObservers.add(this); this._dirty = true; scheduleObservers(); }
    unobserve(t) { this._t.delete(t); }
    disconnect() { this._t.clear(); layoutObservers.delete(this); }
    _fire() {
      const entries = [...this._t].map((t) => { const r = t.getBoundingClientRect(); const box = { inlineSize: r.width, blockSize: r.height }; return { target: t, contentRect: new DOMRect(0, 0, r.width, r.height), borderBoxSize: [box], contentBoxSize: [box], devicePixelContentBoxSize: [box] }; });
      if (entries.length) this._cb(entries, this);
    }
  }
  class IntersectionObserver {
    constructor(cb, opts = {}) { this._cb = cb; this._t = new SetC(); this.root = opts.root || null; this.rootMargin = opts.rootMargin || '0px'; this.thresholds = [].concat(opts.threshold || 0); this._last = new MapC(); }
    observe(t) { this._t.add(t); layoutObservers.add(this); this._dirty = true; scheduleObservers(); }
    unobserve(t) { this._t.delete(t); this._last.delete(t); }
    disconnect() { this._t.clear(); layoutObservers.delete(this); }
    takeRecords() { return []; }
    _fire() {
      const entries = [];
      for (const t of this._t) {
        const r = t.getBoundingClientRect();
        const vis = t._rect() && r.bottom >= 0 && r.top <= viewport.h + 200 && r.right >= 0 && r.left <= viewport.w;
        if (this._last.get(t) === vis) continue;
        this._last.set(t, vis);
        const ih = vis ? Math.max(0, Math.min(r.bottom, viewport.h) - Math.max(r.top, 0)) : 0;
        entries.push({ target: t, isIntersecting: !!vis, intersectionRatio: vis ? (r.height ? Math.min(1, ih / r.height) : 1) : 0, boundingClientRect: r, intersectionRect: vis ? r : new DOMRect(), rootBounds: new DOMRect(0, 0, viewport.w, viewport.h), time: now() - perfOrigin });
      }
      if (entries.length) this._cb(entries, this);
    }
  }
  const layoutObservers = new SetC();
  let observersScheduled = false;
  function scheduleObservers() {
    if (observersScheduled) return;
    observersScheduled = true;
    addTimer(() => { observersScheduled = false; for (const o of layoutObservers) { try { o._fire(); } catch (e) { reportError(e, 'observer'); } } }, 0, false, true);
  }

  // ------------------------------------------------------------ custom elements (autonomous, no shadow DOM)
  const customElementDefs = new MapC();
  const customElements = {
    define(name, cls) {
      name = String(name);
      if (!/^[a-z][a-z0-9._-]*-[a-z0-9._-]*$/.test(name)) throw err('SyntaxError', "'" + name + "' is not a valid custom element name");
      if (customElementDefs.has(name)) throw err('NotSupportedError', "'" + name + "' has already been defined as a custom element");
      customElementDefs.set(name, cls);
      for (const el of findAll(document, (e) => e._tag === name)) upgrade(el, cls);
      const w = whenDefined.get(name);
      if (w) { w.resolve(cls); }
    },
    get(name) { return customElementDefs.get(String(name)); },
    whenDefined(name) {
      if (customElementDefs.has(name)) return PromiseC.resolve(customElementDefs.get(name));
      let w = whenDefined.get(name);
      if (!w) { let res; const p = new PromiseC((r) => (res = r)); w = { p, resolve: res }; whenDefined.set(name, w); }
      return w.p;
    },
    upgrade(root) { for (const el of findAll(root, (e) => customElementDefs.has(e._tag))) upgrade(el, customElementDefs.get(el._tag)); },
  };
  const whenDefined = new MapC();
  let upgrading = null;
  function upgrade(el, cls) {
    if (el._upgraded || !(cls.prototype instanceof HTMLElement)) return;
    el._upgraded = true;
    Object.setPrototypeOf(el, cls.prototype);
    upgrading = el;
    try {
      // construct: HTMLElement's constructor returns the element being upgraded
      Reflect.construct(cls, [], cls);
    } catch (e) {
      reportError(e, 'custom element ' + el._tag);
    }
    upgrading = null;
    if (el.isConnected && typeof el.connectedCallback === 'function') { try { el.connectedCallback(); } catch (e) { reportError(e, 'connectedCallback'); } }
  }
  function upgradeLater(el, cls) { PromiseC.resolve().then(() => upgrade(el, cls)); }

  // ------------------------------------------------------------ connection side effects (scripts, images, custom elements)
  const imgPending = new SetC();
  function connected(n) {
    const walk = (x) => {
      if (x.nodeType !== 1) return;
      if (x._tag === 'script' && !x._started && !x._noexec && readyState !== 'loading-parse') startScript(x);
      if (x._tag === 'img' && x.getAttribute('src') && !x._done) imgPending.add(x);
      if (x._upgraded && typeof x.connectedCallback === 'function') { try { x.connectedCallback(); } catch (e) { reportError(e, 'connectedCallback'); } }
      else if (!x._upgraded && customElementDefs.has(x._tag)) upgrade(x, customElementDefs.get(x._tag));
      if (x.hasAttribute('autofocus') && focusable(x) && !focused) PromiseC.resolve().then(() => x.focus());
      for (const k of x._kids) walk(k);
    };
    walk(n);
  }
  function disconnected(n) {
    const walk = (x) => {
      if (x.nodeType !== 1) return;
      if (x._upgraded && typeof x.disconnectedCallback === 'function') { try { x.disconnectedCallback(); } catch (e) { reportError(e, 'disconnectedCallback'); } }
      if (x === focused) focused = null;
      for (const k of x._kids) walk(k);
    };
    walk(n);
  }

  // ------------------------------------------------------------ scripts
  let currentScript = null;
  let scriptSeq = 0;
  const scriptWaits = new MapC(); // request id -> callback
  const JS_TYPES = /^(|text\/javascript|application\/javascript|application\/x-javascript|text\/ecmascript|application\/ecmascript|text\/jscript|text\/livescript|text\/x-javascript|text\/x-ecmascript|text\/javascript1\.[0-5])$/i;
  function isClassic(el) {
    const t = (el.getAttribute('type') || '').trim();
    const lang = el.getAttribute('language');
    if (t === '' && lang && !/^javascript/i.test(lang)) return false;
    return JS_TYPES.test(t);
  }
  function runScriptText(el, code, url) {
    currentScript = el;
    const e = host.exec(code, url || docURL);
    currentScript = null;
    if (e) {
      send({ op: 'error', text: e });
      const ev = new ErrorEvent('error', { message: e, filename: url || docURL, cancelable: true });
      dispatchWindow(ev);
    }
    afterTask();
  }
  function fetchScript(url, cb) {
    const id = ++scriptSeq;
    scriptWaits.set(id, cb);
    send({ op: 'script', id, url });
  }
  // dynamically inserted scripts
  function startScript(el) {
    if (el._started || !isClassic(el)) return;
    el._started = true;
    const src = el.getAttribute('src');
    if (src !== null) {
      const url = resolveURL(src);
      if (!url) { addTimer(() => dispatch(el, new Event('error')), 0); return; }
      loadingScripts++;
      fetchScript(url, (ok, text) => {
        loadingScripts--;
        if (ok) { runScriptText(el, text, url); dispatch(el, new Event('load')); }
        else dispatch(el, new Event('error'));
        afterTask();
        maybeLoaded();
      });
    } else {
      const code = el.textContent;
      if (code.trim()) addTimer(() => runScriptText(el, code, docURL), 0, false, true);
      else el._started = false; // runs when it gets text
    }
  }
  let loadingScripts = 0;
  // Parser-inserted scripts, executed in document order after the snapshot
  // is built (equivalent to all scripts being deferred).
  function runInitialScripts(then) {
    const list = findAll(document, (e) => e._tag === 'script' && !e.closest('template') && !e.closest('svg'));
    const runnable = list.filter((s) => isClassic(s));
    for (const s of list) s._started = true;
    const asyncs = runnable.filter((s) => s.hasAttribute('async') && s.hasAttribute('src'));
    const ordered = runnable.filter((s) => !asyncs.includes(s));
    // fetch all external scripts in parallel, execute in order
    const results = new MapC();
    let next = 0;
    const pump = () => {
      while (next < ordered.length) {
        const s = ordered[next];
        if (s.hasAttribute('src')) {
          const r = results.get(s);
          if (!r) return;
          next++;
          if (r.ok) { runScriptText(s, r.text, r.url); dispatch(s, new Event('load')); }
          else dispatch(s, new Event('error'));
        } else {
          next++;
          writeTarget = s;
          runScriptText(s, s.textContent, docURL);
          writeTarget = null;
        }
      }
      then();
    };
    for (const s of ordered) {
      if (!s.hasAttribute('src')) continue;
      const url = resolveURL(s.getAttribute('src'));
      if (!url) { results.set(s, { ok: false }); continue; }
      fetchScript(url, (ok, text) => { results.set(s, { ok, text, url }); pump(); });
    }
    for (const s of asyncs) {
      const url = resolveURL(s.getAttribute('src'));
      if (!url) continue;
      loadingScripts++;
      fetchScript(url, (ok, text) => {
        loadingScripts--;
        if (ok) { runScriptText(s, text, url); dispatch(s, new Event('load')); } else dispatch(s, new Event('error'));
        afterTask();
        maybeLoaded();
      });
    }
    pump();
  }
  // document.write: during initial script execution, insert after the running script
  let writeTarget = null;
  function documentWrite(html) {
    if (readyState === 'complete' || readyState === 'interactive') {
      if (readyState === 'complete') send({ op: 'console', level: 'warn', text: 'document.write() after load is ignored' });
      return;
    }
    const anchor = writeTarget || currentScript;
    const parent = anchor ? anchor._parent : document.body;
    if (!parent) return;
    const frag = parseFragment(html, parent.nodeType === 1 ? parent._tag : 'body');
    // scripts written by document.write do run
    for (const s of findAll(frag, (e) => e._tag === 'script')) s._noexec = false;
    parent.insertBefore(frag, anchor ? anchor.nextSibling : null);
  }
  function runJavascriptURL(url) {
    let code = url.replace(/^\s*javascript:/i, '');
    try { code = decodeURIComponent(code); } catch (e) {}
    runScriptText(null, code, docURL);
  }

  // ------------------------------------------------------------ URL helpers
  function resolveURL(rel, base) {
    rel = String(rel).trim();
    try {
      return host.resolve(base || document.baseURI || docURL, rel) || '';
    } catch (e) {
      return '';
    }
  }
  function origin(u) {
    try {
      const x = new URL(u);
      return x.protocol === 'http:' || x.protocol === 'https:' ? x.origin : 'null';
    } catch (e) {
      return 'null';
    }
  }

  // ------------------------------------------------------------ timers and the event loop
  let timerSeq = 0;
  const timers = new MapC(); // id -> {fn, at, interval, args}
  let nesting = 0;
  function addTimer(fn, delay, repeat, internal, args) {
    if (timers.size > 10000) throw err('QuotaExceededError', 'Too many timers');
    delay = Math.max(0, +delay || 0);
    if (nesting > 5 && delay < 4) delay = 4;
    const id = ++timerSeq;
    timers.set(id, { fn, at: now() + delay, interval: repeat ? Math.max(delay, 4) : 0, args: args || [], depth: nesting + 1, internal });
    return id;
  }
  function makeCallable(fn) {
    if (typeof fn === 'function') return fn;
    const code = String(fn);
    return () => runScriptText(null, code, docURL);
  }
  function tick() {
    const t = now();
    // run due timers in deadline order
    for (let guard = 0; guard < 1000; guard++) {
      let best = null, bid = 0;
      for (const [id, x] of timers) if (x.at <= t && (!best || x.at < best.at || (x.at === best.at && id < bid))) { best = x; bid = id; }
      if (!best) break;
      if (best.interval) best.at = Math.max(t, best.at + best.interval);
      else timers.delete(bid);
      nesting = best.depth;
      try {
        best.fn.apply(win, best.args);
      } catch (e) {
        reportError(e, 'timer');
      }
      nesting = 0;
      afterTask();
    }
    // animation frames
    if (rafQueue.length && t >= rafDue) {
      const q = rafQueue;
      rafQueue = [];
      const ts = t - perfOrigin;
      for (const [id, f] of q) { if (!rafCancelled.has(id)) { try { f(ts); } catch (e) { reportError(e, 'requestAnimationFrame'); } } }
      rafCancelled.clear();
      rafDue = t + 16;
      afterTask();
    }
    // images inserted by scripts finish "loading" once the engine knows them
    let next = Infinity;
    for (const x of timers.values()) next = Math.min(next, x.at);
    if (rafQueue.length) next = Math.min(next, rafDue);
    return next === Infinity ? -1 : next;
  }
  let rafQueue = [], rafSeq = 0, rafDue = 0;
  const rafCancelled = new SetC();
  function afterTask() {
    flush();
  }

  // ------------------------------------------------------------ cookies and storage
  function cookieString() {
    return cookieJar.map(([k, v]) => (k ? k + '=' + v : v)).join('; ');
  }
  function setCookie(v) {
    if (v.length > 4096) return;
    if (!/^(https?|file):/.test(docURL)) return;
    const parts = v.split(';');
    const nv = parts[0];
    const eq = nv.indexOf('=');
    const name = eq >= 0 ? nv.slice(0, eq).trim() : '';
    const value = eq >= 0 ? nv.slice(eq + 1).trim() : nv.trim();
    let expired = false, httpOnly = false;
    for (const a of parts.slice(1)) {
      const [k, x = ''] = a.split('=').map((s) => s.trim());
      if (/^max-age$/i.test(k) && /^-?\d+$/.test(x) && +x <= 0) expired = true;
      if (/^expires$/i.test(k) && Date.parse(x) < now()) expired = true;
      if (/^httponly$/i.test(k)) httpOnly = true;
    }
    if (httpOnly) return; // scripts may not create HttpOnly cookies (RFC 6265 §5.3 step 10)
    cookieJar = cookieJar.filter(([k]) => k !== name);
    if (!expired) cookieJar.push([name, value]);
    send({ op: 'cookie', value: v });
  }
  const QUOTA = 5 * 1024 * 1024;
  function storageSize(m) { let n = 0; for (const [k, v] of m) n += k.length + v.length; return n; }
  class Storage {
    constructor(area) { ObjectDefine(this, '_area', { value: area }); }
    get _m() { if (!storageOK) throw err('SecurityError', "Failed to read the 'localStorage' property from 'Window': Access is denied for this document."); return storage[this._area]; }
    get length() { return this._m.size; }
    key(i) { return [...this._m.keys()][i] ?? null; }
    getItem(k) { const v = this._m.get(String(k)); return v === undefined ? null : v; }
    setItem(k, v) {
      k = String(k); v = String(v);
      const m = this._m;
      const old = m.get(k);
      if (storageSize(m) - (old === undefined ? 0 : k.length + old.length) + k.length + v.length > QUOTA) throw err('QuotaExceededError', "Failed to execute 'setItem' on 'Storage': Setting the value of '" + k + "' exceeded the quota.");
      if (old === v) return;
      m.set(k, v);
      send({ op: 'storage', area: this._area, action: 'set', key: k, value: v });
    }
    removeItem(k) { k = String(k); if (this._m.delete(k)) send({ op: 'storage', area: this._area, action: 'remove', key: k }); }
    clear() { if (this._m.size) { this._m.clear(); send({ op: 'storage', area: this._area, action: 'clear' }); } }
  }
  const storageProxy = (area) =>
    new ProxyC(new Storage(area), {
      get(t, k) { if (typeof k !== 'string' || k in t || k in Storage.prototype) { const v = Reflect.get(t, k, t); return typeof v === 'function' ? v.bind(t) : v; } return t.getItem(k) ?? undefined; },
      set(t, k, v) { if (typeof k !== 'string' || k in Storage.prototype) return false; t.setItem(k, v); return true; },
      deleteProperty(t, k) { t.removeItem(k); return true; },
      has(t, k) { return k in Storage.prototype || t._m.has(String(k)); },
      ownKeys(t) { return [...t._m.keys()]; },
      getOwnPropertyDescriptor(t, k) { const v = t._m.get(String(k)); return v === undefined ? undefined : { value: v, enumerable: true, configurable: true, writable: true }; },
    });
  const localStorage = storageProxy('local');
  const sessionStorage = storageProxy('session');

  // ------------------------------------------------------------ network: fetch / XMLHttpRequest (enforced by the browser)
  let fetchSeq = 0;
  const fetchWaits = new MapC();
  const FORBIDDEN = /^(accept-charset|accept-encoding|access-control-request-headers|access-control-request-method|connection|content-length|cookie|cookie2|date|dnt|expect|host|keep-alive|origin|referer|set-cookie|te|trailer|transfer-encoding|upgrade|via|proxy-.*|sec-.*)$/i;
  class Headers {
    constructor(init) {
      ObjectDefine(this, '_l', { value: [], writable: true });
      if (init instanceof Headers) for (const [k, v] of init) this.append(k, v);
      else if (ArrayIsArray(init)) for (const [k, v] of init) this.append(k, v);
      else if (init && typeof init === 'object') for (const k of ObjectKeys(init)) this.append(k, init[k]);
    }
    append(k, v) { k = String(k).toLowerCase(); v = String(v).trim(); if (/[\r\n\0]/.test(v) || !/^[!#$%&'*+.^_`|~0-9a-z-]+$/.test(k)) throw new TypeError("Invalid header '" + k + "'"); this._l.push([k, v]); }
    set(k, v) { this.delete(k); this.append(k, v); }
    get(k) { k = String(k).toLowerCase(); const v = this._l.filter((x) => x[0] === k).map((x) => x[1]); return v.length ? v.join(', ') : null; }
    getSetCookie() { return []; }
    has(k) { k = String(k).toLowerCase(); return this._l.some((x) => x[0] === k); }
    delete(k) { k = String(k).toLowerCase(); this._l = this._l.filter((x) => x[0] !== k); }
    forEach(f, t) { for (const [k, v] of this) f.call(t, v, k, this); }
    *entries() { const keys = [...new SetC(this._l.map((x) => x[0]))].sort(); for (const k of keys) yield [k, this.get(k)]; }
    keys() { return [...this.entries()].map((x) => x[0])[Symbol.iterator](); }
    values() { return [...this.entries()].map((x) => x[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  // bodies are carried as byte arrays (Uint8Array)
  const enc = (s) => new (G.TextEncoder)().encode(s);
  const dec = (b) => new (G.TextDecoder)().decode(b);
  function b64encode(bytes) {
    let s = '';
    for (let i = 0; i < bytes.length; i += 0x8000) s += fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    return BTOA(s);
  }
  function b64decode(s) {
    const bin = ATOB(s || '');
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  }
  async function bodyBytes(body, headers) {
    if (body === null || body === undefined) return null;
    if (typeof body === 'string') { if (headers && !headers.has('content-type')) headers.set('content-type', 'text/plain;charset=UTF-8'); return enc(body); }
    if (body instanceof URLSearchParamsC) { if (headers && !headers.has('content-type')) headers.set('content-type', 'application/x-www-form-urlencoded;charset=UTF-8'); return enc(body.toString()); }
    if (body instanceof FormData) {
      const boundary = '----rwbFormBoundary' + Math.random().toString(36).slice(2);
      let s = '';
      for (const [k, v] of body._l) s += '--' + boundary + '\r\nContent-Disposition: form-data; name="' + k.replace(/"/g, '%22') + '"' + (typeof v === 'object' && v.name !== undefined ? '; filename="' + v.name + '"\r\nContent-Type: ' + (v.type || 'application/octet-stream') : '') + '\r\n\r\n' + (typeof v === 'object' ? dec(v._b) : v) + '\r\n';
      s += '--' + boundary + '--\r\n';
      if (headers) headers.set('content-type', 'multipart/form-data; boundary=' + boundary);
      return enc(s);
    }
    if (body instanceof Blob) { if (headers && body.type && !headers.has('content-type')) headers.set('content-type', body.type); return body._b; }
    if (body instanceof ArrayBuffer) return new Uint8Array(body.slice(0));
    if (ArrayBuffer.isView(body)) return new Uint8Array(body.buffer.slice(body.byteOffset, body.byteOffset + body.byteLength));
    return enc(String(body));
  }
  class Body {
    _consume() { if (this.bodyUsed) return PromiseC.reject(new TypeError('Body has already been consumed.')); this.bodyUsed = true; return PromiseC.resolve(this._bytes || new Uint8Array(0)); }
    text() { return this._consume().then(dec); }
    json() { return this.text().then((t) => JSONparse(t)); }
    arrayBuffer() { return this._consume().then((b) => b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength)); }
    bytes() { return this._consume(); }
    blob() { return this._consume().then((b) => new Blob([b], { type: (this.headers.get('content-type') || '').split(';')[0] })); }
    formData() { return this.text().then((t) => { const f = new FormData(); for (const [k, v] of new URLSearchParamsC(t)) f.append(k, v); return f; }); }
    get body() { const b = this._bytes; if (!b) return null; let done = false; return { getReader: () => ({ read: () => PromiseC.resolve(done ? { done: true, value: undefined } : ((done = true), { done: false, value: b })), releaseLock() {}, cancel() { return PromiseC.resolve(); } }), locked: false, cancel() { return PromiseC.resolve(); } }; }
  }
  class Request extends Body {
    constructor(input, init = {}) {
      super();
      const src = input instanceof Request ? input : null;
      this.url = src ? src.url : resolveURL(String(input));
      if (!this.url) throw new TypeError('Failed to parse URL from ' + input);
      this.method = String(init.method || (src ? src.method : 'GET')).toUpperCase();
      if (/^(CONNECT|TRACE|TRACK)$/.test(this.method)) throw new TypeError("'" + this.method + "' HTTP method is unsupported.");
      this.headers = new Headers(init.headers || (src ? src.headers : undefined));
      this.mode = init.mode || (src ? src.mode : 'cors');
      this.credentials = init.credentials || (src ? src.credentials : 'same-origin');
      this.redirect = init.redirect || 'follow';
      this.cache = init.cache || 'default';
      this.referrer = 'about:client';
      this.signal = init.signal || (src ? src.signal : null);
      this._body = init.body !== undefined ? init.body : src ? src._body : null;
      this.bodyUsed = false;
      if (this._body !== null && this._body !== undefined && (this.method === 'GET' || this.method === 'HEAD')) throw new TypeError('Request with GET/HEAD method cannot have body.');
    }
    clone() { return new Request(this); }
  }
  class Response extends Body {
    constructor(body = null, init = {}) {
      super();
      this.status = init.status === undefined ? 200 : init.status;
      this.statusText = init.statusText || '';
      this.headers = new Headers(init.headers);
      this.type = 'default';
      this.url = '';
      this.redirected = false;
      this.bodyUsed = false;
      this._init = body;
      this._bytes = typeof body === 'string' ? enc(body) : body instanceof Uint8Array ? body : body instanceof ArrayBuffer ? new Uint8Array(body) : body === null ? null : enc(String(body));
    }
    get ok() { return this.status >= 200 && this.status < 300; }
    clone() { const r = new Response(this._bytes, { status: this.status, statusText: this.statusText, headers: this.headers }); r.type = this.type; r.url = this.url; r.redirected = this.redirected; return r; }
    static json(d, init) { return new Response(JSONstringify(d), Object.assign({ headers: { 'content-type': 'application/json' } }, init)); }
    static error() { const r = new Response(null, { status: 0 }); r.type = 'error'; return r; }
    static redirect(u, s = 302) { return new Response(null, { status: s, headers: { location: u } }); }
  }
  function fetch(input, init = {}) {
    let req;
    try { req = new Request(input, init); } catch (e) { return PromiseC.reject(e); }
    if (req.signal && req.signal.aborted) return PromiseC.reject(req.signal.reason || err('AbortError', 'The user aborted a request.'));
    return bodyBytes(req._body, req.headers).then((bytes) =>
      new PromiseC((resolve, reject) => {
        const id = ++fetchSeq;
        const headers = req.headers._l.filter(([k]) => !FORBIDDEN.test(k));
        fetchWaits.set(id, (r) => {
          if (!r.ok) { reject(new TypeError('Failed to fetch' + (r.error ? ': ' + r.error : ''))); return; }
          const res = new Response(r.body ? b64decode(r.body) : null, { status: r.status, statusText: r.statusText || '', headers: r.headers || [] });
          res.url = r.url || req.url;
          res.type = r.rtype || 'basic';
          res.redirected = !!r.redirected;
          resolve(res);
        });
        if (req.signal) req.signal.addEventListener('abort', () => { if (fetchWaits.delete(id)) { send({ op: 'abort', id }); reject(req.signal.reason || err('AbortError', 'The user aborted a request.')); } });
        send({ op: 'fetch', id, url: req.url, method: req.method, headers, body: bytes ? b64encode(bytes) : null, mode: req.mode, credentials: req.credentials, redirect: req.redirect });
      })
    );
  }
  class XMLHttpRequestEventTarget extends EventTarget {}
  defineHandlers(XMLHttpRequestEventTarget.prototype, ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend']);
  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    constructor() {
      super();
      this.readyState = 0;
      this.status = 0;
      this.statusText = '';
      this.responseType = '';
      this.responseURL = '';
      this.timeout = 0;
      this.withCredentials = false;
      this.upload = new XMLHttpRequestEventTarget();
      this._h = new Headers();
      this._rh = null;
      this._bytes = null;
    }
    open(method, url, async = true) {
      if (async === false) throw err('InvalidAccessError', 'Synchronous XMLHttpRequest is not supported by this browser.');
      this._m = String(method).toUpperCase();
      this._u = resolveURL(String(url));
      if (!this._u) throw err('SyntaxError', 'Invalid URL');
      this._h = new Headers();
      this._aborted = false;
      this._set(1);
    }
    _set(s) { this.readyState = s; const ev = new Event('readystatechange'); dispatch(this, ev); if (typeof this.onreadystatechange === 'function') { try { this.onreadystatechange(ev); } catch (e) { reportError(e, 'onreadystatechange'); } } }
    setRequestHeader(k, v) { if (this.readyState !== 1) throw err('InvalidStateError', 'The object\'s state must be OPENED.'); if (!FORBIDDEN.test(k)) this._h.append(k, v); }
    overrideMimeType(m) { this._mime = m; }
    getResponseHeader(k) { return this._rh ? this._rh.get(k) : null; }
    getAllResponseHeaders() { if (!this._rh) return ''; let s = ''; for (const [k, v] of this._rh) s += k + ': ' + v + '\r\n'; return s; }
    get responseText() { if (this.responseType !== '' && this.responseType !== 'text') throw err('InvalidStateError', 'responseText is only available for text responses'); return this._bytes ? dec(this._bytes) : ''; }
    get responseXML() { return null; }
    get response() {
      if (this.readyState !== 4) return this.responseType === '' || this.responseType === 'text' ? '' : null;
      const b = this._bytes || new Uint8Array(0);
      switch (this.responseType) {
        case 'json': try { return JSONparse(dec(b)); } catch (e) { return null; }
        case 'arraybuffer': return b.buffer.slice(b.byteOffset, b.byteOffset + b.byteLength);
        case 'blob': return new Blob([b], { type: (this._rh && this._rh.get('content-type')) || '' });
        case 'document': return new DOMParser().parseFromString(dec(b), 'text/html');
        default: return dec(b);
      }
    }
    _fire(t, extra) { const ev = new ProgressEvent(t, extra || {}); dispatch(this, ev); }
    send(body) {
      if (this.readyState !== 1) throw err('InvalidStateError', 'The object\'s state must be OPENED.');
      const init = { method: this._m, headers: this._h, body: this._m === 'GET' || this._m === 'HEAD' ? null : body, credentials: this.withCredentials ? 'include' : 'same-origin' };
      const ctl = new AbortControllerC();
      init.signal = ctl.signal;
      this._ctl = ctl;
      this._fire('loadstart');
      let timer = 0;
      if (this.timeout > 0) timer = addTimer(() => { ctl.abort(); this._timedOut = true; }, this.timeout);
      fetch(this._u, init).then(
        (r) => r.arrayBuffer().then((buf) => {
          if (timer) timers.delete(timer);
          if (this._aborted) return;
          this.status = r.status;
          this.statusText = r.statusText;
          this.responseURL = r.url;
          this._rh = r.headers;
          this._set(2);
          this._bytes = new Uint8Array(buf);
          this._set(3);
          this._fire('progress', { lengthComputable: true, loaded: buf.byteLength, total: buf.byteLength });
          this._set(4);
          this._fire('load', { loaded: buf.byteLength, total: buf.byteLength });
          this._fire('loadend');
        }),
        () => {
          if (timer) timers.delete(timer);
          if (this._aborted && !this._timedOut) return;
          this.status = 0;
          this._set(4);
          this._fire(this._timedOut ? 'timeout' : 'error');
          this._fire('loadend');
        }
      );
    }
    abort() { if (this._ctl && this.readyState > 0 && this.readyState < 4) { this._aborted = true; this._ctl.abort(); this.readyState = 0; this._fire('abort'); this._fire('loadend'); } }
  }
  for (const [k, v] of Object.entries({ UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 })) { XMLHttpRequest[k] = v; XMLHttpRequest.prototype[k] = v; }
  class FormData {
    constructor(form) {
      ObjectDefine(this, '_l', { value: [], writable: true });
      if (form) {
        for (const e of form.elements) {
          const n = e.getAttribute && e.getAttribute('name');
          if (!n || e.disabled) continue;
          if (e._tag === 'input' && (e.type === 'checkbox' || e.type === 'radio')) { if (e.checked) this.append(n, e.value); }
          else if (e._tag === 'input' && /^(submit|button|reset|image|file)$/.test(e.type)) continue;
          else if (e._tag === 'button') continue;
          else this.append(n, e.value);
        }
      }
    }
    append(k, v, name) { this._l.push([String(k), v instanceof Blob ? Object.assign(v, { name: name || v.name || 'blob' }) : String(v)]); }
    set(k, v, n) { this.delete(k); this.append(k, v, n); }
    get(k) { const x = this._l.find((e) => e[0] === k); return x ? x[1] : null; }
    getAll(k) { return this._l.filter((e) => e[0] === k).map((e) => e[1]); }
    has(k) { return this._l.some((e) => e[0] === k); }
    delete(k) { this._l = this._l.filter((e) => e[0] !== k); }
    forEach(f, t) { for (const [k, v] of this._l) f.call(t, v, k, this); }
    entries() { return this._l.slice()[Symbol.iterator](); }
    keys() { return this._l.map((e) => e[0])[Symbol.iterator](); }
    values() { return this._l.map((e) => e[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  class Blob {
    constructor(parts = [], opts = {}) {
      const chunks = [];
      for (const p of parts) chunks.push(p instanceof Blob ? p._b : p instanceof ArrayBuffer ? new Uint8Array(p) : ArrayBuffer.isView(p) ? new Uint8Array(p.buffer, p.byteOffset, p.byteLength) : enc(String(p)));
      const len = chunks.reduce((a, c) => a + c.length, 0);
      const b = new Uint8Array(len);
      let o = 0;
      for (const c of chunks) { b.set(c, o); o += c.length; }
      ObjectDefine(this, '_b', { value: b });
      this.type = String(opts.type || '').toLowerCase();
    }
    get size() { return this._b.length; }
    text() { return PromiseC.resolve(dec(this._b)); }
    arrayBuffer() { return PromiseC.resolve(this._b.buffer.slice(0)); }
    bytes() { return PromiseC.resolve(this._b.slice()); }
    slice(a = 0, b = this._b.length, type = '') { return new Blob([this._b.slice(a, b)], { type }); }
    stream() { return null; }
  }
  class File extends Blob { constructor(parts, name, opts = {}) { super(parts, opts); this.name = String(name); this.lastModified = opts.lastModified || now(); } }
  class FileReader extends EventTarget {
    constructor() { super(); this.readyState = 0; this.result = null; this.error = null; }
    _read(blob, conv) { this.readyState = 1; PromiseC.resolve().then(() => { this.result = conv(blob._b); this.readyState = 2; const ev = new ProgressEvent('load'); dispatch(this, ev); if (this.onload) this.onload(ev); dispatch(this, new ProgressEvent('loadend')); if (this.onloadend) this.onloadend(ev); afterTask(); }); }
    readAsText(b) { this._read(b, dec); }
    readAsArrayBuffer(b) { this._read(b, (x) => x.buffer.slice(0)); }
    readAsDataURL(b) { this._read(b, (x) => 'data:' + (b.type || 'application/octet-stream') + ';base64,' + b64encode(x)); }
    readAsBinaryString(b) { this._read(b, (x) => { let s = ''; for (const c of x) s += fromCharCode(c); return s; }); }
    abort() {}
  }
  const blobURLs = new MapC();
  let blobSeq = 0;

  // ------------------------------------------------------------ polyfills for a bare ECMAScript realm (V8 has no Web APIs)
  if (typeof G.TextEncoder !== 'function') {
    G.TextEncoder = class TextEncoder {
      get encoding() { return 'utf-8'; }
      encode(s = '') {
        s = String(s);
        const out = [];
        for (let i = 0; i < s.length; i++) {
          let c = s.charCodeAt(i);
          if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) { const d = s.charCodeAt(i + 1); if (d >= 0xdc00 && d < 0xe000) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; } else c = 0xfffd; }
          else if (c >= 0xd800 && c < 0xe000) c = 0xfffd;
          if (c < 0x80) out.push(c);
          else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
          else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
          else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
        }
        return new Uint8Array(out);
      }
      encodeInto(s, dst) { const b = this.encode(s); const n = Math.min(b.length, dst.length); dst.set(b.subarray(0, n)); return { read: s.length, written: n }; }
    };
  }
  if (typeof G.TextDecoder !== 'function') {
    G.TextDecoder = class TextDecoder {
      constructor(label = 'utf-8', opts = {}) { this.encoding = String(label).toLowerCase().replace('utf8', 'utf-8'); this.fatal = !!opts.fatal; this.ignoreBOM = !!opts.ignoreBOM; }
      decode(buf) {
        if (!buf) return '';
        const b = buf instanceof Uint8Array ? buf : ArrayBuffer.isView(buf) ? new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength) : new Uint8Array(buf);
        if (this.encoding !== 'utf-8') { let s = ''; for (const c of b) s += fromCharCode(c); return s; }
        let s = '', i = 0;
        if (!this.ignoreBOM && b[0] === 0xef && b[1] === 0xbb && b[2] === 0xbf) i = 3;
        const chunk = [];
        const push = (c) => { chunk.push(c); if (chunk.length > 8000) { s += fromCharCode.apply(null, chunk); chunk.length = 0; } };
        while (i < b.length) {
          const c = b[i];
          let cp = 0xfffd, n = 1;
          if (c < 0x80) cp = c;
          else if (c >= 0xc2 && c < 0xe0 && (b[i + 1] & 0xc0) === 0x80) { cp = ((c & 31) << 6) | (b[i + 1] & 63); n = 2; }
          else if (c >= 0xe0 && c < 0xf0 && (b[i + 1] & 0xc0) === 0x80 && (b[i + 2] & 0xc0) === 0x80) { cp = ((c & 15) << 12) | ((b[i + 1] & 63) << 6) | (b[i + 2] & 63); n = 3; if (cp < 0x800 || (cp >= 0xd800 && cp < 0xe000)) cp = 0xfffd; }
          else if (c >= 0xf0 && c < 0xf5 && (b[i + 1] & 0xc0) === 0x80 && (b[i + 2] & 0xc0) === 0x80 && (b[i + 3] & 0xc0) === 0x80) { cp = ((c & 7) << 18) | ((b[i + 1] & 63) << 12) | ((b[i + 2] & 63) << 6) | (b[i + 3] & 63); n = 4; if (cp < 0x10000 || cp > 0x10ffff) cp = 0xfffd; }
          if (cp === 0xfffd && this.fatal && c >= 0x80) throw new TypeError('The encoded data was not valid.');
          if (cp > 0xffff) { cp -= 0x10000; push(0xd800 + (cp >> 10)); push(0xdc00 + (cp & 1023)); } else push(cp);
          i += n;
        }
        return s + fromCharCode.apply(null, chunk);
      }
    };
  }
  const B64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  if (typeof G.btoa !== 'function') {
    G.btoa = function btoa(s) {
      s = String(s);
      let out = '';
      for (let i = 0; i < s.length; i += 3) {
        const a = s.charCodeAt(i), b = s.charCodeAt(i + 1), c = s.charCodeAt(i + 2);
        if (a > 255 || b > 255 || c > 255) throw err('InvalidCharacterError', "Failed to execute 'btoa': The string to be encoded contains characters outside of the Latin1 range.");
        const n = (a << 16) | ((b || 0) << 8) | (c || 0);
        out += B64[n >> 18] + B64[(n >> 12) & 63] + (i + 1 < s.length ? B64[(n >> 6) & 63] : '=') + (i + 2 < s.length ? B64[n & 63] : '=');
      }
      return out;
    };
    G.atob = function atob(s) {
      s = String(s).replace(/[\t\n\f\r ]/g, '');
      if (s.length % 4 === 0) s = s.replace(/==?$/, '');
      if (s.length % 4 === 1 || /[^A-Za-z0-9+/]/.test(s)) throw err('InvalidCharacterError', "Failed to execute 'atob': The string to be decoded is not correctly encoded.");
      let out = '', buf = 0, bits = 0;
      for (const ch of s) { buf = (buf << 6) | B64.indexOf(ch); bits += 6; if (bits >= 8) { bits -= 8; out += fromCharCode((buf >> bits) & 255); } }
      return out;
    };
  }
  const ATOB = G.atob, BTOA = G.btoa;
  // URL / URLSearchParams (WHATWG URL API over the engine's RFC 3986 parser)
  let URLSearchParamsC = G.URLSearchParams;
  if (typeof URLSearchParamsC !== 'function') {
    const qenc = (s) => encodeURIComponent(s).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
    const qdec = (s) => { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (e) { return s; } };
    URLSearchParamsC = class URLSearchParams {
      constructor(init = '') {
        ObjectDefine(this, '_l', { value: [], writable: true });
        ObjectDefine(this, '_u', { value: null, writable: true });
        if (typeof init === 'string') { this._parse(init); }
        else if (init instanceof URLSearchParams || ArrayIsArray(init)) for (const [k, v] of init) this._l.push([String(k), String(v)]);
        else if (init && typeof init === 'object') { if (typeof init[Symbol.iterator] === 'function') for (const [k, v] of init) this._l.push([String(k), String(v)]); else for (const k of ObjectKeys(init)) this._l.push([k, String(init[k])]); }
      }
      _parse(s) { this._l = []; s = s.replace(/^\?/, ''); for (const p of s.split('&')) { if (!p) continue; const i = p.indexOf('='); this._l.push(i < 0 ? [qdec(p), ''] : [qdec(p.slice(0, i)), qdec(p.slice(i + 1))]); } }
      _upd() { if (this._u) this._u._setSearch(this.toString()); }
      get size() { return this._l.length; }
      append(k, v) { this._l.push([String(k), String(v)]); this._upd(); }
      delete(k, v) { this._l = this._l.filter((e) => e[0] !== k || (v !== undefined && e[1] !== String(v))); this._upd(); }
      get(k) { const e = this._l.find((x) => x[0] === k); return e ? e[1] : null; }
      getAll(k) { return this._l.filter((x) => x[0] === k).map((x) => x[1]); }
      has(k, v) { return this._l.some((x) => x[0] === k && (v === undefined || x[1] === String(v))); }
      set(k, v) { const i = this._l.findIndex((x) => x[0] === k); if (i < 0) this._l.push([k, String(v)]); else { this._l[i][1] = String(v); this._l = this._l.filter((x, j) => x[0] !== k || j === i); } this._upd(); }
      sort() { this._l.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this._upd(); }
      forEach(f, t) { for (const [k, v] of this._l) f.call(t, v, k, this); }
      entries() { return this._l.map((e) => e.slice())[Symbol.iterator](); }
      keys() { return this._l.map((e) => e[0])[Symbol.iterator](); }
      values() { return this._l.map((e) => e[1])[Symbol.iterator](); }
      [Symbol.iterator]() { return this.entries(); }
      toString() { return this._l.map(([k, v]) => qenc(k) + '=' + qenc(v)).join('&'); }
    };
    G.URLSearchParams = URLSearchParamsC;
  }
  if (typeof G.URL !== 'function') {
    const RE = /^([a-zA-Z][a-zA-Z0-9+.-]*:)(?:\/\/(?:([^:@\/?#]*)(?::([^@\/?#]*))?@)?(\[[^\]]*\]|[^:\/?#]*)(?::(\d*))?)?([^?#]*)(\?[^#]*)?(#.*)?$/;
    const DEF = { 'http:': '80', 'https:': '443', 'ws:': '80', 'wss:': '443', 'ftp:': '21' };
    class URL {
      constructor(u, base) {
        let abs = base === undefined ? host.resolve('', String(u)) : host.resolve(String(base instanceof URL ? base.href : base), String(u));
        if (!abs) throw new TypeError("Failed to construct 'URL': Invalid URL");
        this._set(abs);
      }
      _set(abs) {
        const m = RE.exec(abs);
        if (!m) throw new TypeError("Failed to construct 'URL': Invalid URL");
        ObjectDefine(this, '_p', { value: { protocol: m[1].toLowerCase(), username: m[2] || '', password: m[3] || '', hostname: (m[4] || '').toLowerCase(), port: m[5] && m[5] !== DEF[m[1].toLowerCase()] ? m[5] : '', pathname: m[6] || (m[4] !== undefined ? '/' : ''), search: m[7] && m[7] !== '?' ? m[7] : '', hash: m[8] && m[8] !== '#' ? m[8] : '', special: m[4] !== undefined }, writable: true, configurable: true });
        if (this._sp) this._sp._parse(this._p.search);
      }
      get href() { const p = this._p; return p.protocol + (p.special ? '//' + (p.username ? p.username + (p.password ? ':' + p.password : '') + '@' : '') + p.hostname + (p.port ? ':' + p.port : '') : '') + p.pathname + p.search + p.hash; }
      set href(v) { this._set(host.resolve('', String(v)) || (() => { throw new TypeError('Invalid URL'); })()); }
      get origin() { const p = this._p; return /^(https?|wss?|ftp):$/.test(p.protocol) ? p.protocol + '//' + this.host : 'null'; }
      get protocol() { return this._p.protocol; }
      set protocol(v) { v = String(v).replace(/:?$/, ':').toLowerCase(); if (/^[a-z][a-z0-9+.-]*:$/.test(v)) this._p.protocol = v; }
      get username() { return this._p.username; }
      set username(v) { this._p.username = encodeURIComponent(v); }
      get password() { return this._p.password; }
      set password(v) { this._p.password = encodeURIComponent(v); }
      get host() { return this._p.hostname + (this._p.port ? ':' + this._p.port : ''); }
      set host(v) { const [h, p] = String(v).split(':'); this._p.hostname = h.toLowerCase(); if (p !== undefined) this.port = p; }
      get hostname() { return this._p.hostname; }
      set hostname(v) { this._p.hostname = String(v).toLowerCase(); }
      get port() { return this._p.port; }
      set port(v) { v = String(v).replace(/\D.*$/, ''); this._p.port = v === DEF[this._p.protocol] ? '' : v; }
      get pathname() { return this._p.pathname; }
      set pathname(v) { v = String(v); this._p.pathname = (v.startsWith('/') || !this._p.special ? '' : '/') + v.replace(/[ "#<>?`{}]/g, encodeURIComponent); }
      get search() { return this._p.search; }
      set search(v) { v = String(v); this._setSearch(v.replace(/^\?/, '')); if (this._sp) this._sp._parse(this._p.search); }
      _setSearch(s) { this._p.search = s ? '?' + s.replace(/[ "#<>]/g, encodeURIComponent) : ''; }
      get searchParams() { if (!this._sp) { ObjectDefine(this, '_sp', { value: new URLSearchParamsC(this._p.search) }); this._sp._u = this; } return this._sp; }
      get hash() { return this._p.hash; }
      set hash(v) { v = String(v).replace(/^#/, ''); this._p.hash = v ? '#' + v.replace(/[ "<>`]/g, encodeURIComponent) : ''; }
      toString() { return this.href; }
      toJSON() { return this.href; }
      static canParse(u, b) { try { new URL(u, b); return true; } catch (e) { return false; } }
      static parse(u, b) { try { return new URL(u, b); } catch (e) { return null; } }
    }
    G.URL = URL;
  }
  G.URL.createObjectURL = (blob) => { const u = 'blob:' + origin(docURL) + '/' + ++blobSeq + '-' + Math.random().toString(36).slice(2); blobURLs.set(u, blob); return u; };
  G.URL.revokeObjectURL = (u) => { blobURLs.delete(u); };
  class AbortSignalC extends EventTarget {
    constructor() { super(); this.aborted = false; this.reason = undefined; }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    static abort(r) { const c = new AbortControllerC(); c.abort(r); return c.signal; }
    static timeout(ms) { const c = new AbortControllerC(); addTimer(() => c.abort(err('TimeoutError', 'signal timed out')), ms); return c.signal; }
    static any(list) { const c = new AbortControllerC(); for (const s of list) { if (s.aborted) { c.abort(s.reason); break; } s.addEventListener('abort', () => c.abort(s.reason)); } return c.signal; }
  }
  defineHandlers(AbortSignalC.prototype, ['abort']);
  class AbortControllerC {
    constructor() { this.signal = new AbortSignalC(); }
    abort(reason) { const s = this.signal; if (s.aborted) return; s.aborted = true; s.reason = reason === undefined ? err('AbortError', 'signal is aborted without reason') : reason; dispatch(s, new Event('abort')); }
  }
  const structuredCloneImpl = (v, seen = new MapC()) => {
    if (v === null || typeof v !== 'object') { if (typeof v === 'function' || typeof v === 'symbol') throw err('DataCloneError', String(v) + ' could not be cloned.'); return v; }
    if (seen.has(v)) return seen.get(v);
    let out;
    if (v instanceof Date) out = new Date(v.getTime());
    else if (v instanceof RegExp) out = new RegExp(v.source, v.flags);
    else if (v instanceof MapC) { out = new MapC(); seen.set(v, out); for (const [k, x] of v) out.set(structuredCloneImpl(k, seen), structuredCloneImpl(x, seen)); return out; }
    else if (v instanceof SetC) { out = new SetC(); seen.set(v, out); for (const x of v) out.add(structuredCloneImpl(x, seen)); return out; }
    else if (ArrayBuffer.isView(v)) out = v.slice();
    else if (v instanceof ArrayBuffer) out = v.slice(0);
    else if (v instanceof Node) throw err('DataCloneError', 'Node could not be cloned.');
    else if (ArrayIsArray(v)) { out = []; seen.set(v, out); for (let i = 0; i < v.length; i++) out[i] = structuredCloneImpl(v[i], seen); return out; }
    else { out = {}; seen.set(v, out); for (const k of ObjectKeys(v)) out[k] = structuredCloneImpl(v[k], seen); return out; }
    seen.set(v, out);
    return out;
  };
  const cryptoObj = G.crypto && typeof G.crypto.getRandomValues === 'function' ? G.crypto : {
    getRandomValues(a) {
      if (!ArrayBuffer.isView(a) || a instanceof Float32Array || a instanceof Float64Array) throw new TypeError("Failed to execute 'getRandomValues': The provided ArrayBufferView is of type float.");
      if (a.byteLength > 65536) throw err('QuotaExceededError', "The ArrayBufferView's byte length exceeds 65536.");
      const bytes = host.random(a.byteLength);
      new Uint8Array(a.buffer, a.byteOffset, a.byteLength).set(bytes);
      return a;
    },
    randomUUID() {
      const b = new Uint8Array(16);
      this.getRandomValues(b);
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      const h = [...b].map((x) => x.toString(16).padStart(2, '0')).join('');
      return h.slice(0, 8) + '-' + h.slice(8, 12) + '-' + h.slice(12, 16) + '-' + h.slice(16, 20) + '-' + h.slice(20);
    },
    subtle: undefined,
  };

  // ------------------------------------------------------------ window
  const win = G;
  const location = {
    get href() { return docURL; },
    set href(v) { navigate(String(v), false); },
    get origin() { return origin(docURL); },
    get protocol() { try { return new URL(docURL).protocol; } catch (e) { return ''; } },
    set protocol(v) { const u = new URL(docURL); u.protocol = v; navigate(u.href, false); },
    get host() { try { return new URL(docURL).host; } catch (e) { return ''; } },
    set host(v) { const u = new URL(docURL); u.host = v; navigate(u.href, false); },
    get hostname() { try { return new URL(docURL).hostname; } catch (e) { return ''; } },
    set hostname(v) { const u = new URL(docURL); u.hostname = v; navigate(u.href, false); },
    get port() { try { return new URL(docURL).port; } catch (e) { return ''; } },
    set port(v) { const u = new URL(docURL); u.port = v; navigate(u.href, false); },
    get pathname() { try { return new URL(docURL).pathname; } catch (e) { return ''; } },
    set pathname(v) { const u = new URL(docURL); u.pathname = v; navigate(u.href, false); },
    get search() { try { return new URL(docURL).search; } catch (e) { return ''; } },
    set search(v) { const u = new URL(docURL); u.search = v; navigate(u.href, false); },
    get hash() { try { return new URL(docURL).hash; } catch (e) { return ''; } },
    set hash(v) { const u = new URL(docURL); u.hash = v; navigate(u.href, false); },
    assign(u) { navigate(String(u), false); },
    replace(u) { navigate(String(u), true); },
    reload() { send({ op: 'reload' }); },
    toString() { return docURL; },
    get ancestorOrigins() { return staticList([]); },
  };
  function navigate(url, replace) {
    if (/^\s*javascript:/i.test(url)) { runJavascriptURL(url); return; }
    const abs = resolveURL(url);
    if (!abs) throw err('SyntaxError', "'" + url + "' is not a valid URL.");
    send({ op: 'navigate', url: abs, replace: !!replace });
  }
  const history = {
    get length() { return histLen; },
    get state() { return histState; },
    get scrollRestoration() { return 'auto'; },
    set scrollRestoration(v) {},
    pushState(state, title, url) { changeState(state, url, false); },
    replaceState(state, title, url) { changeState(state, url, true); },
    back() { send({ op: 'go', delta: -1 }); },
    forward() { send({ op: 'go', delta: 1 }); },
    go(d = 0) { if (+d === 0) send({ op: 'reload' }); else send({ op: 'go', delta: +d | 0 }); },
  };
  function changeState(state, url, replace) {
    let abs = docURL;
    if (url !== undefined && url !== null) {
      abs = resolveURL(String(url));
      if (!abs) throw err('SecurityError', 'Invalid URL');
      const a = new URL(abs), b = new URL(docURL);
      if (a.origin !== b.origin || a.protocol !== b.protocol || (a.origin === 'null' && a.pathname !== b.pathname)) {
        throw err('SecurityError', "Failed to execute '" + (replace ? 'replaceState' : 'pushState') + "' on 'History': A history state object with URL '" + abs + "' cannot be created in a document with origin '" + origin(docURL) + "'.");
      }
    }
    const cloned = state === undefined ? null : structuredCloneImpl(state);
    let ser;
    try { ser = JSONstringify(cloned); } catch (e) { ser = 'null'; }
    if (ser && ser.length > 2 * 1024 * 1024) throw err('DataCloneError', 'State object is too large');
    histState = cloned;
    docURL = abs;
    if (!replace) histLen++;
    send({ op: 'pushState', url: abs, state: ser === undefined ? 'null' : ser, replace: !!replace });
  }
  const navigator = {
    userAgent: '', appName: 'Netscape', appVersion: '5.0', appCodeName: 'Mozilla', product: 'Gecko', productSub: '20030107', vendor: '', vendorSub: '',
    platform: '', language: 'en-US', languages: ['en-US', 'en'], onLine: true, cookieEnabled: true, doNotTrack: null, hardwareConcurrency: 4, maxTouchPoints: 0, deviceMemory: 4,
    webdriver: false, pdfViewerEnabled: false, plugins: staticList([]), mimeTypes: staticList([]),
    javaEnabled() { return false; },
    sendBeacon(url, data) { fetch(url, { method: 'POST', body: data, keepalive: true }).catch(() => {}); return true; },
    clipboard: { writeText(t) { send({ op: 'clipboard', text: String(t) }); return PromiseC.resolve(); }, readText() { return PromiseC.reject(err('NotAllowedError', 'Clipboard read is not allowed.')); } },
    permissions: { query(d) { return PromiseC.resolve({ state: 'denied', name: d && d.name, onchange: null, addEventListener() {} }); } },
    storage: { estimate() { return PromiseC.resolve({ quota: QUOTA, usage: storageSize(storage.local) }); }, persist() { return PromiseC.resolve(false); }, persisted() { return PromiseC.resolve(false); } },
    userActivation: { get isActive() { return now() < activation; }, get hasBeenActive() { return activation > 0; } },
    vibrate() { return false; },
    registerProtocolHandler() {},
    share() { return PromiseC.reject(err('NotAllowedError', 'Sharing is not supported')); },
    canShare() { return false; },
  };
  const screen = {
    get width() { return Math.max(viewport.w, 1280); }, get height() { return Math.max(viewport.h, 800); },
    get availWidth() { return this.width; }, get availHeight() { return this.height; }, availLeft: 0, availTop: 0,
    colorDepth: 24, pixelDepth: 24, orientation: { type: 'landscape-primary', angle: 0, addEventListener() {}, removeEventListener() {} },
  };
  const performance = {
    timeOrigin: perfOrigin,
    now: () => now() - perfOrigin,
    mark() {}, measure() {}, clearMarks() {}, clearMeasures() {},
    getEntries: () => [], getEntriesByType: () => [], getEntriesByName: () => [],
    timing: { navigationStart: perfOrigin, loadEventEnd: 0, domContentLoadedEventEnd: 0 },
    navigation: { type: 0, redirectCount: 0 },
    toJSON() { return {}; },
  };
  const mediaLists = new SetC();
  function evalMedia(q) {
    q = String(q).toLowerCase().trim();
    if (!q) return true;
    return q.split(',').some((part) => {
      part = part.trim();
      let negate = false;
      if (part.startsWith('not ')) { negate = true; part = part.slice(4); }
      part = part.replace(/^only\s+/, '');
      const conds = part.split(/\s+and\s+/);
      let ok = true;
      for (let c of conds) {
        c = c.trim();
        if (c === 'all' || c === 'screen') continue;
        if (c === 'print' || c === 'speech') { ok = false; continue; }
        const m = /^\(\s*([a-z-]+)\s*(?::\s*([^)]+))?\)$/.exec(c);
        if (!m) { ok = false; continue; }
        const [, f, rawv] = m;
        const v = (rawv || '').trim();
        const px = (s) => { const n = parseFloat(s); return /em$/.test(s) ? n * 16 : n; };
        switch (f) {
          case 'min-width': ok = ok && viewport.w >= px(v); break;
          case 'max-width': ok = ok && viewport.w <= px(v); break;
          case 'width': ok = ok && viewport.w === px(v); break;
          case 'min-height': ok = ok && viewport.h >= px(v); break;
          case 'max-height': ok = ok && viewport.h <= px(v); break;
          case 'orientation': ok = ok && (v === 'landscape') === viewport.w >= viewport.h; break;
          case 'prefers-color-scheme': ok = ok && (v === 'dark') === viewport.dark; break;
          case 'prefers-reduced-motion': ok = ok && v !== 'reduce'; break;
          case 'prefers-contrast': ok = ok && v === 'no-preference'; break;
          case 'hover': ok = ok && (v === '' || v === 'hover'); break;
          case 'any-hover': ok = ok && (v === '' || v === 'hover'); break;
          case 'pointer': case 'any-pointer': ok = ok && (v === '' || v === 'fine'); break;
          case 'min-resolution': ok = ok && viewport.dpr >= parseFloat(v); break;
          case 'max-resolution': ok = ok && viewport.dpr <= parseFloat(v); break;
          case '-webkit-min-device-pixel-ratio': case 'min-device-pixel-ratio': ok = ok && viewport.dpr >= parseFloat(v); break;
          case 'display-mode': ok = ok && v === 'browser'; break;
          case 'color': break;
          default: ok = false;
        }
      }
      return negate ? !ok : ok;
    });
  }
  class MediaQueryList extends EventTarget {
    constructor(q) { super(); this.media = String(q); this._m = evalMedia(q); }
    get matches() { return this._m; }
    addListener(f) { this.addEventListener('change', f); mediaLists.add(this); }
    removeListener(f) { this.removeEventListener('change', f); }
    addEventListener(t, f, o) { super.addEventListener(t, f, o); mediaLists.add(this); }
  }
  defineHandlers(MediaQueryList.prototype, ['change']);
  function getComputedStyle(el, pseudo) {
    const decl = new CSSStyleDeclaration(null);
    const own = el && el._attrs ? parseDecls(el._attrs.get('style') || '') : [];
    const d = new MapC(own.map(([k, v]) => [k, v]));
    const rendered = el && el._rect && el._rect();
    if (!d.has('display')) d.set('display', !rendered && el && el.isConnected ? 'none' : /^(span|a|b|i|em|strong|code|img|label|small|sub|sup|abbr|input|select|button|textarea)$/.test(el && el._tag) ? 'inline' : 'block');
    if (!d.has('visibility')) d.set('visibility', 'visible');
    if (!d.has('opacity')) d.set('opacity', '1');
    if (!d.has('position')) d.set('position', 'static');
    if (rendered) { d.set('width', rendered[2] + 'px'); d.set('height', rendered[3] + 'px'); }
    decl._own = [...d].map(([k, v]) => [k, v, '']);
    return new ProxyC(decl, { get(t, k) { if (typeof k !== 'string' || k in t) { const v = t[k]; return typeof v === 'function' ? v.bind(t) : v; } return t.getPropertyValue(kebab(k)); }, set() { throw err('NoModificationAllowedError', 'Computed styles are read-only.'); } });
  }
  function dispatchWindow(ev) { return dispatch(win, ev); }
  let alerts = 0;
  const windowProps = {
    window: { get: () => win }, self: { get: () => win }, frames: { get: () => win }, top: { get: () => win }, parent: { get: () => win }, opener: { value: null, writable: true },
    frameElement: { value: null }, length: { get: () => 0 }, closed: { value: false }, name: { value: '', writable: true }, status: { value: '', writable: true },
    document: { get: () => document }, location: { get: () => location, set: (v) => (location.href = v) }, history: { get: () => history },
    navigator: { get: () => navigator }, clientInformation: { get: () => navigator }, screen: { get: () => screen }, performance: { get: () => performance },
    localStorage: { get: () => localStorage }, sessionStorage: { get: () => sessionStorage }, crypto: { get: () => cryptoObj }, customElements: { get: () => customElements },
    innerWidth: { get: () => viewport.w }, innerHeight: { get: () => viewport.h }, outerWidth: { get: () => viewport.w }, outerHeight: { get: () => viewport.h + 80 },
    devicePixelRatio: { get: () => viewport.dpr }, scrollX: { get: () => viewport.sx }, scrollY: { get: () => viewport.sy }, pageXOffset: { get: () => viewport.sx }, pageYOffset: { get: () => viewport.sy },
    screenX: { value: 0 }, screenY: { value: 0 }, screenLeft: { value: 0 }, screenTop: { value: 0 }, isSecureContext: { get: () => /^https:|^http:\/\/(localhost|127\.0\.0\.1)[:/]/.test(docURL) },
    origin: { get: () => origin(docURL) }, visualViewport: { get: () => ({ width: viewport.w, height: viewport.h, scale: 1, offsetLeft: 0, offsetTop: 0, pageLeft: viewport.sx, pageTop: viewport.sy, addEventListener() {}, removeEventListener() {} }) },
    console: { value: { log: consoleOut('log'), info: consoleOut('info'), warn: consoleOut('warn'), error: consoleOut('error'), debug: consoleOut('debug'), trace: consoleOut('debug'), dir: consoleOut('log'), dirxml: consoleOut('log'), table: consoleOut('log'), group: consoleOut('log'), groupCollapsed: consoleOut('log'), groupEnd() {}, time() {}, timeEnd() {}, timeLog() {}, count() {}, countReset() {}, assert(c, ...a) { if (!c) consoleOut('error')('Assertion failed:', ...a); }, clear() {} }, writable: true },
  };
  const windowFns = {
    setTimeout: (fn, ms, ...args) => addTimer(makeCallable(fn), ms, false, false, args),
    setInterval: (fn, ms, ...args) => addTimer(makeCallable(fn), ms, true, false, args),
    clearTimeout: (id) => { timers.delete(id); },
    clearInterval: (id) => { timers.delete(id); },
    requestAnimationFrame: (f) => { const id = ++rafSeq; rafQueue.push([id, f]); if (!rafDue || rafDue < now()) rafDue = now() + 16; return id; },
    cancelAnimationFrame: (id) => { rafCancelled.add(id); },
    requestIdleCallback: (f, o) => addTimer(() => f({ didTimeout: false, timeRemaining: () => 10 }), 1),
    cancelIdleCallback: (id) => timers.delete(id),
    queueMicrotask: (f) => { PromiseC.resolve().then(f).catch((e) => reportError(e, 'microtask')); },
    structuredClone: (v) => structuredCloneImpl(v),
    alert: (m) => { if (alerts++ < 20) send({ op: 'alert', text: String(m === undefined ? '' : m).slice(0, 2000) }); },
    confirm: (m) => { if (alerts++ < 20) send({ op: 'alert', text: String(m === undefined ? '' : m).slice(0, 2000), kind: 'confirm' }); return false; },
    prompt: (m) => { if (alerts++ < 20) send({ op: 'alert', text: String(m === undefined ? '' : m).slice(0, 2000), kind: 'prompt' }); return null; },
    print: () => {},
    stop: () => {},
    focus: () => {},
    blur: () => {},
    close: () => {},
    moveTo: () => {}, moveBy: () => {}, resizeTo: () => {}, resizeBy: () => {},
    open: (url, target) => {
      if (url === undefined || url === '' || url === 'about:blank') return null;
      const abs = resolveURL(String(url));
      if (!abs) return null;
      if (/^javascript:/i.test(abs)) return null;
      send({ op: 'open', url: abs, target: String(target || '') });
      return null;
    },
    scrollTo: (x, y) => { if (x && typeof x === 'object') { y = x.top; x = x.left; } y = +y; if (isNaN(y)) y = viewport.sy; viewport.sy = Math.max(0, Math.min(y, viewport.docH - viewport.h)); send({ op: 'scroll', y: viewport.sy }); },
    scrollBy: (x, y) => { if (x && typeof x === 'object') { y = x.top; } win.scrollTo(0, viewport.sy + (+y || 0)); },
    getComputedStyle,
    matchMedia: (q) => new MediaQueryList(q),
    postMessage: (data, targetOrigin) => {
      const d = structuredCloneImpl(data);
      addTimer(() => dispatchWindow(new MessageEvent('message', { data: d, origin: origin(docURL), source: win })), 0);
    },
    getSelection: () => selection,
    reportError: (e) => reportError(e),
    fetch,
    atob: ATOB,
    btoa: BTOA,
  };
  const ctors = {
    Node, Element, HTMLElement, HTMLUnknownElement, SVGElement, SVGSVGElement, Text, Comment, CDATASection, CharacterData, Document, HTMLDocument: Document, XMLDocument, DocumentFragment, DocumentType, Attr,
    NodeList, HTMLCollection, DOMTokenList, CSSStyleDeclaration, DOMRect, DOMRectReadOnly: DOMRect, DOMException, DOMParser, XMLSerializer, TreeWalker, NodeFilter, Range, Selection: Object,
    EventTarget, Event, CustomEvent, UIEvent, MouseEvent, PointerEvent, WheelEvent, KeyboardEvent, FocusEvent, InputEvent, SubmitEvent, PopStateEvent, HashChangeEvent, ErrorEvent, ProgressEvent, MessageEvent, PageTransitionEvent, StorageEvent, AnimationEvent, TransitionEvent,
    MutationObserver, MutationRecord, ResizeObserver, IntersectionObserver, Headers, Request, Response, XMLHttpRequest, XMLHttpRequestEventTarget, FormData, Blob, File, FileReader, Storage, MediaQueryList, FontFace,
    AbortController: AbortControllerC, AbortSignal: AbortSignalC,
    Image: function Image(w, h) { const i = document.createElement('img'); if (w !== undefined) i.width = w; if (h !== undefined) i.height = h; return i; },
    Option: function Option(text = '', value, defSel, sel) { const o = document.createElement('option'); o.text = text; if (value !== undefined) o.value = value; if (defSel) o.defaultSelected = true; if (sel) o.selected = true; return o; },
    Audio: function Audio(src) { const a = document.createElement('audio'); if (src) a.src = src; return a; },
    Window: function Window() { throw new TypeError('Illegal constructor'); },
    ShadowRoot: class ShadowRoot extends DocumentFragment {},
    CSSStyleSheet: class CSSStyleSheet { constructor() { this.cssRules = []; } insertRule() { return 0; } deleteRule() {} replace() { return PromiseC.resolve(this); } replaceSync() {} },
    StyleSheet: class StyleSheet {},
    CSSRule: class CSSRule {},
    NamedNodeMap: class NamedNodeMap {},
    SVGGraphicsElement: SVGElement,
    HTMLFrameSetElement: HTMLElement,
    Touch: class Touch {},
    TouchEvent: class TouchEvent extends UIEvent {},
    CompositionEvent: class CompositionEvent extends UIEvent {},
    ClipboardEvent: class ClipboardEvent extends Event {},
    DragEvent: class DragEvent extends MouseEvent {},
    BeforeUnloadEvent: class BeforeUnloadEvent extends Event {},
    Location: function Location() { throw new TypeError('Illegal constructor'); },
    History: function History() { throw new TypeError('Illegal constructor'); },
  };
  for (const [k, v] of Object.entries(TAGS)) ctors[v.name] = v;
  for (const c of [HTMLAnchorElement, HTMLImageElement, HTMLScriptElement, HTMLLinkElement, HTMLStyleElement, HTMLMetaElement, HTMLTemplateElement, HTMLIFrameElement, HTMLCanvasElement, HTMLMediaElement, HTMLVideoElement, HTMLAudioElement, HTMLDetailsElement, HTMLDialogElement, HTMLLabelElement, HTMLTableElement, HTMLTableSectionElement, HTMLTableRowElement, HTMLTableCellElement, HTMLInputElement, HTMLTextAreaElement, HTMLSelectElement, HTMLOptionElement, HTMLButtonElement, HTMLFieldSetElement, HTMLOutputElement, HTMLFormElement, HTMLAreaElement]) ctors[c.name] = c;
  for (const [n, c] of Object.entries(ifaceClasses)) ctors[n] = c;
  ctors.Image.prototype = HTMLImageElement.prototype;
  ctors.Option.prototype = HTMLOptionElement.prototype;
  // custom element constructors: `class X extends HTMLElement { constructor(){ super(); } }`
  const RealHTMLElement = HTMLElement;
  const HTMLElementCtor = function HTMLElement() {
    if (upgrading) return upgrading;
    const nt = new.target;
    for (const [name, cls] of customElementDefs) {
      if (cls === nt) {
        const el = document._make(name, HTML_NS);
        el._upgraded = true;
        Object.setPrototypeOf(el, nt.prototype);
        return el;
      }
    }
    throw new TypeError('Illegal constructor');
  };
  HTMLElementCtor.prototype = RealHTMLElement.prototype;
  ObjectDefine(RealHTMLElement.prototype, 'constructor', { value: HTMLElementCtor, writable: true, configurable: true });
  ctors.HTMLElement = HTMLElementCtor;

  function installGlobals() {
    for (const [k, d] of Object.entries(windowProps)) ObjectDefine(win, k, Object.assign({ configurable: true, enumerable: true }, d));
    for (const [k, f] of Object.entries(windowFns)) ObjectDefine(win, k, { value: f, writable: true, configurable: true, enumerable: true });
    for (const [k, c] of Object.entries(ctors)) ObjectDefine(win, k, { value: c, writable: true, configurable: true });
    for (const m of ['addEventListener', 'removeEventListener', 'dispatchEvent']) ObjectDefine(win, m, { value: EventTarget.prototype[m], writable: true, configurable: true });
    defineHandlers(win, EVENT_NAMES.concat(WINDOW_EVENTS));
    for (const k of ['URL', 'URLSearchParams', 'TextEncoder', 'TextDecoder']) if (G[k]) ObjectDefine(win, k, { value: G[k], writable: true, configurable: true });
  }

  // ------------------------------------------------------------ user input from the browser
  function nodeFor(id) { return id >= 0 ? byId.get(id) || null : null; }
  function activateClick(target, ev, trusted) {
    // checkbox / radio: toggle before dispatch, revert if cancelled (legacy-pre-activation)
    const input = target.closest ? target.closest('input,button,a[href],area[href],label,summary,select,textarea') : null;
    let undo = null;
    if (input && input._tag === 'input' && (input.type === 'checkbox' || input.type === 'radio') && !input.disabled) {
      const was = input.checked;
      const others = input.type === 'radio' && input.name ? findAll(input.form || document, (e) => e._tag === 'input' && e.type === 'radio' && e.name === input.name && e.checked) : [];
      if (input.type === 'checkbox') setChecked(input, !was); else setChecked(input, true);
      undo = () => { setChecked(input, was); for (const o of others) setChecked(o, true); };
    }
    const ok = dispatch(target, ev);
    if (!ok) { if (undo) undo(); return { action: 'none' }; }
    if (!input) return { action: 'default' };
    if (input._tag === 'input' && (input.type === 'checkbox' || input.type === 'radio')) {
      if (undo) {
        dispatch(input, new InputEvent('input', { bubbles: true, composed: true }));
        dispatch(input, new Event('change', { bubbles: true }));
      }
      return { action: 'none' };
    }
    if ((input._tag === 'a' || input._tag === 'area') && input.hasAttribute('href')) {
      const href = input.getAttribute('href');
      if (/^\s*javascript:/i.test(href)) { runJavascriptURL(href); return { action: 'none' }; }
      const url = resolveURL(href);
      if (!url) return { action: 'none' };
      const target_ = (input.getAttribute('target') || '').toLowerCase();
      return { action: 'navigate', url, newTab: target_ === '_blank' || ev.ctrlKey || ev.metaKey || (target_ !== '' && target_ !== '_self' && target_ !== '_top' && target_ !== '_parent') };
    }
    if ((input._tag === 'button' && input.type === 'submit') || (input._tag === 'input' && (input.type === 'submit' || input.type === 'image'))) {
      if (input.disabled) return { action: 'none' };
      const form = input.form;
      if (form) {
        if (!form.hasAttribute('novalidate') && !input.hasAttribute('formnovalidate') && !form.checkValidity()) {
          const bad = form.elements.find((e) => e.checkValidity && !e.checkValidity());
          if (bad) { dispatch(bad, new Event('invalid', { cancelable: true })); send({ op: 'status', text: (bad.validationMessage || 'Please fill out this field.') }); }
          return { action: 'none' };
        }
        submitForm(form, input);
      }
      return { action: 'none' };
    }
    if (input._tag === 'input' && input.type === 'reset' || (input._tag === 'button' && input.type === 'reset')) { if (input.form) input.form.reset(); return { action: 'none' }; }
    if (input._tag === 'label') {
      const c = input.control;
      if (c && c !== target && !c.contains(target)) c.click();
      return { action: 'none' };
    }
    if (input._tag === 'summary') {
      const d = input._parent;
      if (d && d._tag === 'details') { d.toggleAttribute('open'); dispatch(d, new Event('toggle')); }
      return { action: 'none' };
    }
    return { action: 'default' };
  }
  function handleInput(m) {
    const t = nodeFor(m.target);
    switch (m.kind) {
      case 'click': case 'auxclick': case 'dblclick': case 'contextmenu': {
        activation = now() + 5000;
        const target = t || document.body;
        if (!target) return { action: 'default' };
        const init = { bubbles: true, cancelable: true, composed: true, view: win, clientX: m.x - viewport.sx, clientY: m.y - viewport.sy, button: m.button || 0, buttons: 0, ctrlKey: !!m.ctrl, shiftKey: !!m.shift, altKey: !!m.alt, metaKey: !!m.meta, detail: m.kind === 'dblclick' ? 2 : 1 };
        if (m.kind === 'click') {
          dispatch(target, new PointerEvent('pointerdown', init));
          dispatch(target, new MouseEvent('mousedown', init));
          if (focusable(target) || target.closest('a[href],button,input,select,textarea,[tabindex]')) { const f = target.closest('a[href],button,input,select,textarea,[tabindex]'); if (f && f !== focused) setFocus(f, false); }
          dispatch(target, new PointerEvent('pointerup', init));
          dispatch(target, new MouseEvent('mouseup', init));
          const ev = new PointerEvent('click', init);
          ev.isTrusted = true;
          return activateClick(target, ev, true);
        }
        const ev = new MouseEvent(m.kind, init);
        ev.isTrusted = true;
        return { action: dispatch(target, ev) ? 'default' : 'none' };
      }
      case 'key': {
        activation = now() + 5000;
        const target = (t && t.isConnected ? t : null) || (focused && focused.isConnected ? focused : null) || document.body || document.documentElement;
        if (!target) return { action: 'default' };
        const init = { bubbles: true, cancelable: true, composed: true, view: win, key: m.key, code: m.code || '', ctrlKey: !!m.ctrl, shiftKey: !!m.shift, altKey: !!m.alt, metaKey: !!m.meta, repeat: !!m.repeat };
        const ev = new KeyboardEvent(m.type || 'keydown', init);
        ev.isTrusted = true;
        let ok = dispatch(target, ev);
        if (ok && (m.type || 'keydown') === 'keydown' && m.key.length === 1 && !m.ctrl && !m.meta) ok = dispatch(target, new KeyboardEvent('keypress', init)) && ok;
        // implicit submission (HTML §4.10.21.2)
        if (ok && (m.type || 'keydown') === 'keydown' && m.key === 'Enter' && target._tag === 'input' && !/^(checkbox|radio|button|submit|reset|file|image)$/.test(target.type)) {
          const form = target.form;
          if (form) {
            const btn = form.elements.find((e) => (e._tag === 'button' && e.type === 'submit') || (e._tag === 'input' && (e.type === 'submit' || e.type === 'image')));
            if (btn) { if (!btn.disabled) btn.click(); }
            else if (form.elements.filter((e) => e._tag === 'input' && !/^(hidden|checkbox|radio|button|submit|reset|file|image)$/.test(e.type)).length <= 1) submitForm(form, null);
          }
          return { action: 'none' };
        }
        return { action: ok ? 'default' : 'none' };
      }
      case 'input': {
        if (!t) return { action: 'none' };
        if (t._tag === 'select') setValue(t, m.value, true);
        else setValue(t, m.value, true);
        t._changedSinceFocus = true;
        dispatch(t, new InputEvent('input', { bubbles: true, composed: true, data: m.data === undefined ? null : m.data, inputType: m.inputType || 'insertText' }));
        if (t._tag === 'select') { t._changedSinceFocus = false; dispatch(t, new Event('change', { bubbles: true })); }
        return { action: 'none' };
      }
      case 'change': {
        if (t && t._changedSinceFocus) { t._changedSinceFocus = false; dispatch(t, new Event('change', { bubbles: true })); }
        return { action: 'none' };
      }
      case 'focus': { if (t) setFocus(t, false); return { action: 'none' }; }
      case 'blur': { if (focused) setFocus(null, false); return { action: 'none' }; }
      case 'mouseover': {
        const init = { bubbles: true, cancelable: true, view: win, clientX: m.x - viewport.sx, clientY: m.y - viewport.sy };
        const old = nodeFor(m.from);
        if (old && old.isConnected) {
          dispatch(old, new MouseEvent('mouseout', Object.assign({ relatedTarget: t }, init)));
          for (let n = old; n && n.nodeType === 1 && !(t && n.contains(t)); n = n._parent) dispatch(n, new MouseEvent('mouseleave', { relatedTarget: t, clientX: init.clientX, clientY: init.clientY }));
        }
        if (t) {
          dispatch(t, new MouseEvent('mouseover', Object.assign({ relatedTarget: old }, init)));
          const chain = [];
          for (let n = t; n && n.nodeType === 1 && !(old && n.contains(old)); n = n._parent) chain.unshift(n);
          for (const n of chain) dispatch(n, new MouseEvent('mouseenter', { relatedTarget: old, clientX: init.clientX, clientY: init.clientY }));
        }
        return { action: 'none' };
      }
      case 'mousemove': { if (t) dispatch(t, new MouseEvent('mousemove', { bubbles: true, cancelable: true, view: win, clientX: m.x - viewport.sx, clientY: m.y - viewport.sy })); return { action: 'none' }; }
      case 'wheel': { const target = t || document.body; if (target) return { action: dispatch(target, new WheelEvent('wheel', { bubbles: true, cancelable: true, view: win, deltaY: m.dy || 0, clientX: m.x - viewport.sx, clientY: m.y - viewport.sy })) ? 'default' : 'none' }; return { action: 'default' }; }
    }
    return { action: 'default' };
  }

  // ------------------------------------------------------------ build the document from the engine snapshot
  function buildFromSnapshot(snap) {
    document = new Document();
    nextId = snap.next;
    const build = (t, parent) => {
      const [id, type, name, attrs, kids] = t;
      let n;
      switch (type) {
        case 9: n = document; break;
        case 10: n = new DocumentType(name); break;
        case 3: n = new Text(name); break;
        case 8: n = new Comment(name); break;
        case 1: {
          const inSvg = name === 'svg' || (parent && parent._ns === SVG_NS && parent._tag !== 'foreignobject');
          n = document._make(name, inSvg ? SVG_NS : HTML_NS);
          for (const [k, v] of attrs) n._attrs.set(k, v);
          break;
        }
        default: n = new Comment('');
      }
      n._doc = document;
      n._eid = id;
      byId.set(id, n);
      if (parent) {
        // template contents live in the template's content fragment in the DOM,
        // but stay under the template element in the engine
        const target = parent._tag === 'template' ? parent.content : parent;
        target._kids.push(n);
        n._parent = target;
      }
      if (kids && (type === 1 || type === 9)) for (const k of kids) build(k, n);
      return n;
    };
    build(snap.tree, null);
    for (const [id, v] of snap.values || []) { const n = byId.get(id); if (n) n._value = v; }
    for (const [id, v] of snap.checked || []) { const n = byId.get(id); if (n) n._checked = v; }
  }

  let loadFired = false, domReady = false, imagesDone = false;
  function maybeLoaded() {
    if (loadFired || !domReady || loadingScripts > 0 || !imagesDone) return;
    loadFired = true;
    readyState = 'complete';
    dispatch(document, new Event('readystatechange'));
    dispatchWindow(new Event('load'));
    dispatchWindow(new PageTransitionEvent('pageshow'));
    afterTask();
    send({ op: 'loaded' });
  }

  function start(init) {
    docURL = init.url;
    referrer = init.referrer || '';
    histLen = init.histLen || 1;
    histState = init.state ? JSONparse(init.state) : null;
    navigator.userAgent = init.userAgent || 'Mozilla/5.0 rwb/1.0';
    navigator.platform = init.platform || '';
    navigator.appVersion = navigator.userAgent.replace(/^Mozilla\//, '');
    Object.assign(viewport, init.viewport || {});
    storageOK = init.storage !== false;
    for (const [k, v] of init.local || []) storage.local.set(k, v);
    for (const [k, v] of init.session || []) storage.session.set(k, v);
    cookieJar = (init.cookie || '').split(/;\s*/).filter(Boolean).map((c) => { const i = c.indexOf('='); return i < 0 ? ['', c] : [c.slice(0, i), c.slice(i + 1)]; });
    installGlobals();
    buildFromSnapshot(init.snapshot);
    readyState = 'loading';
    runInitialScripts(() => {
      readyState = 'interactive';
      dispatch(document, new Event('readystatechange'));
      domReady = true;
      dispatch(document, new Event('DOMContentLoaded', { bubbles: true }));
      afterTask();
      send({ op: 'ready' });
      for (const img of findAll(document, (e) => e._tag === 'img')) imgPending.add(img);
      maybeLoaded();
    });
  }

  // messages from the browser
  function receive(json) {
    let m;
    try { m = JSONparse(json); } catch (e) { return; }
    switch (m.type) {
      case 'start': start(m); break;
      case 'event': {
        let r = { action: 'default' };
        try { r = handleInput(m); } catch (e) { reportError(e, 'event'); }
        afterTask();
        if (m.seq) send(Object.assign({ op: 'done', seq: m.seq }, r));
        break;
      }
      case 'script': { const cb = scriptWaits.get(m.id); if (cb) { scriptWaits.delete(m.id); cb(m.ok, m.text || ''); } break; }
      case 'fetch': { const cb = fetchWaits.get(m.id); if (cb) { fetchWaits.delete(m.id); try { cb(m); } catch (e) { reportError(e, 'fetch'); } } break; }
      case 'layout': {
        const resized = m.vw !== undefined && (m.vw !== viewport.w || m.vh !== viewport.h);
        const darkChanged = m.dark !== undefined && m.dark !== viewport.dark;
        if (m.vw !== undefined) { viewport.w = m.vw; viewport.h = m.vh; }
        if (m.docW !== undefined) { viewport.docW = m.docW; viewport.docH = m.docH; }
        if (m.dark !== undefined) viewport.dark = m.dark;
        if (m.rects) {
          rects.clear();
          const r = m.rects;
          for (let i = 0; i + 4 < r.length; i += 5) rects.set(r[i], [r[i + 1], r[i + 2], r[i + 3], r[i + 4]]);
        }
        if (resized) dispatchWindow(new UIEvent('resize'));
        if (resized || darkChanged) for (const mq of mediaLists) { const v = evalMedia(mq.media); if (v !== mq._m) { mq._m = v; const ev = new Event('change'); ev.matches = v; ev.media = mq.media; dispatch(mq, ev); } }
        if (layoutObservers.size) for (const o of layoutObservers) { try { o._fire(); } catch (e) { reportError(e, 'observer'); } }
        break;
      }
      case 'scroll': { viewport.sy = m.y; viewport.sx = m.x || 0; dispatch(document, new Event('scroll', { bubbles: true })); if (layoutObservers.size) for (const o of layoutObservers) { try { o._fire(); } catch (e) {} } break; }
      case 'images': {
        // images finished: fire load/error on <img> elements
        for (const [url, ok, w, h] of m.list || []) {
          for (const img of imgPending) {
            if (img.src === url) {
              imgPending.delete(img);
              img._done = true;
              img._natural = ok ? [w, h] : [0, 0];
              dispatch(img, new Event(ok ? 'load' : 'error'));
            }
          }
        }
        if (m.all) {
          imagesDone = true;
          for (const img of imgPending) { if (!img.getAttribute('src')) continue; img._done = true; }
        }
        maybeLoaded();
        break;
      }
      case 'popstate': {
        docURL = m.url;
        histState = m.state ? JSONparse(m.state) : null;
        dispatchWindow(new PopStateEvent('popstate', { state: histState }));
        break;
      }
      case 'hashchange': {
        const old = docURL;
        docURL = m.url;
        if (m.state !== undefined) histState = m.state ? JSONparse(m.state) : null;
        if (m.pop) dispatchWindow(new PopStateEvent('popstate', { state: histState }));
        addTimer(() => dispatchWindow(new HashChangeEvent('hashchange', { oldURL: old, newURL: docURL })), 0);
        break;
      }
      case 'histLen': histLen = m.n; break;
      case 'eval': consoleEval(m); break;
      case 'storage': {
        // another page of the same origin changed localStorage
        const s = storage.local;
        const old = s.has(m.key) ? s.get(m.key) : null;
        if (m.action === 'set') s.set(m.key, m.value); else if (m.action === 'remove') s.delete(m.key); else s.clear();
        dispatchWindow(new StorageEvent('storage', { key: m.action === 'clear' ? null : m.key, oldValue: old, newValue: m.action === 'set' ? m.value : null, url: m.url || '', storageArea: localStorage }));
        break;
      }
      case 'cookie': cookieJar = (m.value || '').split(/;\s*/).filter(Boolean).map((c) => { const i = c.indexOf('='); return i < 0 ? ['', c] : [c.slice(0, i), c.slice(i + 1)]; }); break;
      case 'visibility': dispatch(document, new Event('visibilitychange', { bubbles: true })); break;
      case 'unload': dispatchWindow(new PageTransitionEvent('pagehide')); dispatchWindow(new Event('unload')); break;
    }
    afterTask();
  }
  // ---- developer tools console
  function inspect(v, depth = 0, seen = new SetC()) {
    if (v === null) return 'null';
    if (v === undefined) return 'undefined';
    const t = typeof v;
    if (t === 'string') return depth ? JSONstringify(v) : v;
    if (t === 'number' || t === 'boolean' || t === 'bigint') return String(v) + (t === 'bigint' ? 'n' : '');
    if (t === 'symbol') return v.toString();
    if (t === 'function') { const src = Function.prototype.toString.call(v); return (/^class\b/.test(src) ? 'class ' : 'ƒ ') + (v.name || 'anonymous') + (/^class\b/.test(src) ? '' : '()'); }
    if (seen.has(v)) return '[Circular]';
    if (v instanceof Element) {
      let s = '<' + v.localName;
      for (const [k, x] of v._attrs) s += ' ' + k + '="' + (x.length > 40 ? x.slice(0, 40) + '…' : x) + '"';
      return s + '>' + (v._kids.length ? '…</' + v.localName + '>' : (VOID.has(v.localName) ? '' : '</' + v.localName + '>'));
    }
    if (v instanceof Node) return v.nodeType === 3 ? '#text ' + JSONstringify(v._data.slice(0, 80)) : v.nodeType === 9 ? '#document' : v.nodeName;
    if (v === win) return 'Window';
    if (v instanceof Error) return (v.stack ? String(v.stack) : (v.name || 'Error') + ': ' + v.message);
    if (v instanceof Date) return isNaN(v) ? 'Invalid Date' : v.toISOString();
    if (v instanceof RegExp) return String(v);
    if (v instanceof PromiseC) return 'Promise {…}';
    seen.add(v);
    if (depth > 2) return ArrayIsArray(v) ? '[…]' : '{…}';
    try {
      if (ArrayIsArray(v) || ArrayBuffer.isView(v) || v instanceof NodeList) {
        const a = ArrayFrom(v);
        const items = a.slice(0, 100).map((x) => inspect(x, depth + 1, seen));
        return (v.constructor && v.constructor.name !== 'Array' ? v.constructor.name + '(' + a.length + ') ' : '(' + a.length + ') ') + '[' + items.join(', ') + (a.length > 100 ? ', …' : '') + ']';
      }
      if (v instanceof MapC) return 'Map(' + v.size + ') {' + [...v].slice(0, 50).map(([k, x]) => inspect(k, depth + 1, seen) + ' => ' + inspect(x, depth + 1, seen)).join(', ') + '}';
      if (v instanceof SetC) return 'Set(' + v.size + ') {' + [...v].slice(0, 50).map((x) => inspect(x, depth + 1, seen)).join(', ') + '}';
      const name = v.constructor && v.constructor !== Object && v.constructor.name ? v.constructor.name + ' ' : '';
      const keys = ObjectKeys(v).filter((k) => !k.startsWith('_'));
      return name + '{' + keys.slice(0, 50).map((k) => (/^[A-Za-z_$][\w$]*$/.test(k) ? k : JSONstringify(k)) + ': ' + inspect(v[k], depth + 1, seen)).join(', ') + (keys.length > 50 ? ', …' : '') + '}';
    } catch (e) {
      return '[object]';
    }
  }
  function consoleEval(m) {
    const sel = typeof m.selected === 'number' ? byId.get(m.selected) || null : null;
    const helpers = { $0: sel, $: (s, r) => (r || document).querySelector(s), $$: (s, r) => ArrayFrom((r || document).querySelectorAll(s)), $_: lastResult,
      inspect: (el) => { if (el instanceof Node && el._eid !== undefined) send({ op: 'inspect', node: el._eid }); return el; },
      copy: (x) => send({ op: 'clipboard', text: typeof x === 'string' ? x : inspect(x) }), clear: () => send({ op: 'clearConsole' }), dir: (x) => x, keys: ObjectKeys, values: Object.values };
    const installed = [];
    for (const k of ObjectKeys(helpers)) {
      // page globals win, like in other browsers
      if (k in G && !(k === '$0' || k === '$_') ) continue;
      ObjectDefine(G, k, { value: helpers[k], writable: true, configurable: true });
      installed.push(k);
    }
    const code = String(m.code);
    let result, ok = true;
    try {
      if (/^\s*\{[\s\S]*\}\s*$/.test(code)) {
        try { result = GEVAL('(' + code + ')'); } catch (e) { result = GEVAL(code); }
      } else result = GEVAL(code);
    } catch (e) {
      ok = false;
      result = e;
    }
    for (const k of installed) { try { delete G[k]; } catch (e) {} }
    const report = (ok2, v) => {
      if (ok2) lastResult = v;
      send({ op: 'evalResult', id: m.id, ok: ok2, text: ok2 ? inspect(v) : 'Uncaught ' + (v && v.stack ? String(v.stack).split('\n').filter((l) => !/runtime\.js|at eval \(|<anonymous>|blob:|port\.onmessage/.test(l)).slice(0, 6).join('\n') : inspect(v)) });
    };
    if (ok && result instanceof PromiseC) {
      report(true, result);
      result.then((v) => send({ op: 'evalResult', id: m.id, ok: true, text: 'Promise resolved: ' + inspect(v) }), (e) => report(false, e));
    } else report(ok, result);
    afterTask();
  }
  let lastResult;

  // The host calls flush() after draining the microtask queue; it returns the
  // next timer deadline (ms since the epoch, or -1).
  function nextDeadline() {
    let next = Infinity;
    for (const x of timers.values()) next = Math.min(next, x.at);
    if (rafQueue.length) next = Math.min(next, rafDue);
    return next === Infinity ? -1 : next;
  }
  return {
    receive,
    tick() { tick(); },
    flush() { flush(); return nextDeadline(); },
  };
});
