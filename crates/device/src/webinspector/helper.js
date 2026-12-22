function () {
  // Lumipane's page helper: lives on the page's window (non-enumerable) for
  // the life of the document. Refs (@e1...) map to elements through WeakRefs,
  // nothing is written into the DOM. Every call returns {ok, value} or
  // {ok: false, error}.
  'use strict';
  let refs = new Map();
  let next = 1;
  const INTERACTIVE = new Set(['button', 'link', 'checkbox', 'radio', 'switch', 'tab', 'menuitem', 'menuitemcheckbox',
    'menuitemradio', 'option', 'combobox', 'textbox', 'searchbox', 'slider', 'spinbutton', 'treeitem', 'listbox']);
  const STRUCTURE = new Set(['navigation', 'main', 'banner', 'contentinfo', 'complementary', 'form', 'dialog', 'alertdialog',
    'list', 'table', 'iframe', 'heading', 'img', 'video', 'alert', 'search', 'tablist', 'menu', 'toolbar']);
  const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'TEMPLATE', 'HEAD', 'META', 'LINK', 'BR', 'WBR']);
  const HEADINGS = { H1: 1, H2: 2, H3: 3, H4: 4, H5: 5, H6: 6 };
  const BUTTON_TYPES = ['button', 'submit', 'reset', 'image', 'file'];

  const clean = (s, n) => {
    s = String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
    return n && s.length > n ? s.slice(0, n - 1) + '…' : s;
  };
  const textOf = el => clean(el.innerText !== undefined ? el.innerText : el.textContent);

  function roleOf(el) {
    const explicit = el.getAttribute('role');
    if (explicit && explicit.trim()) return explicit.trim().split(/\s+/)[0].toLowerCase();
    const t = el.tagName;
    if (HEADINGS[t]) return 'heading';
    switch (t) {
      case 'A': case 'AREA': return el.hasAttribute('href') ? 'link' : null;
      case 'BUTTON': case 'SUMMARY': return 'button';
      case 'SELECT': return (el.multiple || el.size > 1) ? 'listbox' : 'combobox';
      case 'TEXTAREA': return 'textbox';
      case 'INPUT': {
        const ty = (el.getAttribute('type') || 'text').toLowerCase();
        if (ty === 'hidden') return null;
        return ({ button: 'button', submit: 'button', reset: 'button', image: 'button', file: 'button', color: 'button',
          checkbox: 'checkbox', radio: 'radio', range: 'slider', number: 'spinbutton', search: 'searchbox' })[ty] || 'textbox';
      }
      case 'OPTION': return 'option';
      case 'IMG': return el.getAttribute('alt') === '' ? null : 'img';
      case 'NAV': return 'navigation';
      case 'MAIN': return 'main';
      case 'HEADER': return 'banner';
      case 'FOOTER': return 'contentinfo';
      case 'ASIDE': return 'complementary';
      case 'FORM': return 'form';
      case 'DIALOG': return 'dialog';
      case 'UL': case 'OL': return 'list';
      case 'TABLE': return 'table';
      case 'IFRAME': return 'iframe';
      case 'VIDEO': return 'video';
    }
    if (el.isContentEditable && !(el.parentElement && el.parentElement.isContentEditable)) return 'textbox';
    return null;
  }

  function nameOf(el, role) {
    let v = el.getAttribute('aria-label');
    if (v && v.trim()) return clean(v, 120);
    v = el.getAttribute('aria-labelledby');
    if (v) {
      const t = v.split(/\s+/).map(id => { const x = document.getElementById(id); return x ? textOf(x) : ''; }).join(' ');
      if (t.trim()) return clean(t, 120);
    }
    const t = el.tagName;
    if (t === 'INPUT' || t === 'TEXTAREA' || t === 'SELECT') {
      const ty = (el.type || '').toLowerCase();
      if (ty === 'button' || ty === 'submit' || ty === 'reset') return clean(el.value || ty, 120);
      if (ty === 'image') return clean(el.alt || 'image', 120);
      if (el.labels && el.labels.length) return clean(Array.from(el.labels).map(textOf).join(' '), 120);
      return clean(el.getAttribute('placeholder') || el.getAttribute('title') || el.getAttribute('name') || '', 120);
    }
    if (t === 'IMG' || t === 'AREA') return clean(el.getAttribute('alt') || el.getAttribute('title') || '', 120);
    if (role && STRUCTURE.has(role) && role !== 'heading') return clean(el.getAttribute('title') || '', 120);
    const s = textOf(el);
    if (s) return clean(s, 120);
    const img = el.querySelector('img[alt]');
    if (img && img.alt.trim()) return clean(img.alt, 120);
    const svg = el.querySelector('svg title');
    if (svg && svg.textContent.trim()) return clean(svg.textContent, 120);
    return clean(el.getAttribute('title') || '', 120);
  }

  // Text of an element and its inline descendants (block children have
  // their own nodes).
  function inlineText(el) {
    let s = '';
    for (const n of el.childNodes) {
      if (n.nodeType === 3) s += n.nodeValue;
      else if (n.nodeType === 1 && !SKIP.has(n.tagName)) {
        const st = getComputedStyle(n);
        if (st.display === 'none') continue;
        if (st.display.startsWith('inline') && !isInteractive(n, roleOf(n), st, false, false)) s += inlineText(n);
        else if (st.display.startsWith('inline')) s += ' ' + (n.innerText || '') + ' ';
        else s += ' ';
      }
    }
    return s;
  }

  function ownText(el) {
    for (const n of el.childNodes) if (n.nodeType === 3 && n.nodeValue.trim()) return true;
    return false;
  }

  function isInteractive(el, role, st, parentPointer, inInteractive) {
    if (role && INTERACTIVE.has(role)) return true;
    if (el.hasAttribute('onclick')) return true;
    const ti = el.getAttribute('tabindex');
    if (ti !== null && +ti >= 0 && el !== document.body) return true;
    if (st.cursor === 'pointer' && !parentPointer && !inInteractive && el !== document.body) return true;
    return false;
  }

  function view() {
    const vv = window.visualViewport;
    return vv ? { x: vv.offsetLeft, y: vv.offsetTop, width: vv.width, height: vv.height, scale: vv.scale }
      : { x: 0, y: 0, width: innerWidth, height: innerHeight, scale: 1 };
  }

  const inView = (r, v) => r.right > v.x && r.bottom > v.y && r.left < v.x + v.width && r.top < v.y + v.height;
  const rectOf = el => { const r = el.getBoundingClientRect(); return [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)]; };

  function visible(el) {
    const r = el.getBoundingClientRect();
    if (!(r.width > 0 && r.height > 0)) return false;
    const st = getComputedStyle(el);
    if (st.visibility === 'hidden' || st.visibility === 'collapse') return false;
    for (let e = el; e && e.nodeType === 1; e = e.parentElement) {
      if (parseFloat(getComputedStyle(e).opacity) === 0) return false;
    }
    return true;
  }

  function state(el, node, role) {
    const t = el.tagName;
    if (t === 'INPUT' || t === 'TEXTAREA') {
      const ty = (el.type || '').toLowerCase();
      if (ty === 'checkbox' || ty === 'radio') node.checked = el.checked;
      else if (!BUTTON_TYPES.includes(ty)) {
        node.value = ty === 'password' ? (el.value ? '••••' : '') : clean(el.value, 200);
        if (el.placeholder && node.name !== clean(el.placeholder, 120)) node.placeholder = clean(el.placeholder, 80);
      }
      if (el.readOnly) node.readonly = true;
    } else if (t === 'SELECT') {
      const o = el.selectedOptions && el.selectedOptions[0];
      node.value = o ? clean(o.text, 120) : '';
    } else if (el.isContentEditable && role === 'textbox') {
      node.value = clean(el.innerText, 200);
    }
    const ac = el.getAttribute('aria-checked');
    if (ac) node.checked = ac === 'true' ? true : ac === 'mixed' ? 'mixed' : false;
    if (el.disabled || el.getAttribute('aria-disabled') === 'true') node.disabled = true;
    const ex = el.getAttribute('aria-expanded');
    if (ex) node.expanded = ex === 'true';
    if (el.getAttribute('aria-selected') === 'true') node.selected = true;
    if (document.activeElement === el && el !== document.body) node.focused = true;
    if (role === 'heading') node.level = HEADINGS[t] || +el.getAttribute('aria-level') || 2;
    if (t === 'A' && el.href) node.href = el.href.length > 200 ? el.href.slice(0, 199) + '…' : el.href;
  }

  function remember(el) {
    const ref = 'e' + next++;
    refs.set(ref, new WeakRef(el));
    return ref;
  }

  function snapshot(a) {
    refs = new Map();
    next = 1;
    const v = view();
    const max = a.max || 1500;
    const nodes = [];
    let truncated = false;
    function walk(el, depth, inText, parentPointer, inInteractive) {
      if (nodes.length >= max) { truncated = true; return; }
      if (SKIP.has(el.tagName)) return;
      const st = getComputedStyle(el);
      if (st.display === 'none' || parseFloat(st.opacity) === 0) return;
      if (inText && !st.display.startsWith('inline')) inText = false;
      const role = roleOf(el);
      const interactive = isInteractive(el, role, st, parentPointer, inInteractive);
      let kind = null;
      if (interactive) kind = role && INTERACTIVE.has(role) ? role : (role || 'clickable');
      else if (!a.interactive) {
        if (role && STRUCTURE.has(role)) kind = role;
        else if (!inText && ownText(el)) kind = 'text';
      }
      let childDepth = depth;
      let childInText = inText;
      if (kind && st.visibility !== 'hidden' && st.visibility !== 'collapse') {
        const r = el.getBoundingClientRect();
        const on = inView(r, v);
        if (r.width > 0 && r.height > 0 && (a.full || on)) {
          const node = { ref: remember(el), role: kind, depth: a.interactive ? 0 : depth };
          node.name = kind === 'text' ? clean(inlineText(el), 200) : nameOf(el, role);
          state(el, node, role);
          node.rect = [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)];
          if (!on) node.offscreen = true;
          nodes.push(node);
          childDepth = depth + 1;
          if (kind === 'text' || kind === 'heading' || interactive) childInText = true;
        }
      }
      const kids = el.shadowRoot ? Array.from(el.shadowRoot.children).concat(Array.from(el.children)) : el.children;
      const pointer = st.cursor === 'pointer';
      for (const c of kids) walk(c, childDepth, childInText, pointer, inInteractive || interactive);
    }
    walk(document.body || document.documentElement, 0, false, false, false);
    return {
      url: location.href, title: document.title, nodes, truncated,
      viewport: { x: v.x, y: v.y, width: v.width, height: v.height, scale: v.scale, innerWidth, innerHeight,
        scrollX, scrollY, dpr: devicePixelRatio },
    };
  }

  function describe(el) {
    const role = roleOf(el);
    const tag = el.tagName.toLowerCase();
    const name = nameOf(el, role);
    return (role || tag) + (name ? ' "' + clean(name, 60) + '"' : '') + (role && role !== tag ? ' <' + tag + '>' : '');
  }

  function matchText(el, q) {
    const vals = [el.getAttribute('aria-label'), el.getAttribute('alt'), el.getAttribute('title'), el.getAttribute('placeholder')];
    if ((el.tagName === 'INPUT') && BUTTON_TYPES.includes((el.type || '').toLowerCase())) vals.push(el.value);
    for (const v of vals) if (v && v.toLowerCase().includes(q)) return true;
    return false;
  }

  // Elements for a query, best first: visible, exact, on screen, in order.
  function search(by, query, name) {
    const q = clean(query).toLowerCase();
    let hits = [];
    if (by === 'selector') {
      try { hits = Array.from(document.querySelectorAll(query)); } catch (e) { throw new Error('bad selector ' + JSON.stringify(query) + ': ' + e.message); }
    } else if (by === 'role') {
      const n = name ? clean(name).toLowerCase() : null;
      hits = Array.from(document.querySelectorAll('body *')).filter(el => roleOf(el) === q && (!n || nameOf(el, q).toLowerCase().includes(n)));
    } else if (by === 'label') {
      hits = Array.from(document.querySelectorAll('input,textarea,select,[contenteditable],[role=textbox],[role=searchbox],[role=combobox]'))
        .filter(el => nameOf(el, roleOf(el)).toLowerCase().includes(q) || (el.getAttribute('placeholder') || '').toLowerCase().includes(q));
    } else {
      const all = Array.from(document.querySelectorAll('body, body *')).filter(el => !SKIP.has(el.tagName));
      let found = all.filter(el => (el.textContent || '').toLowerCase().includes(q) || matchText(el, q));
      found = found.filter(el => textOf(el).toLowerCase().includes(q) || matchText(el, q));
      const set = new Set(found);
      // The deepest matches, raised to their clickable ancestor.
      found = found.filter(el => !Array.from(el.children).some(c => set.has(c)));
      const up = 'a[href],button,[role=button],[role=link],[role=tab],[role=menuitem],[role=checkbox],[role=radio],[role=option],label,summary,input,select,textarea,[onclick]';
      hits = Array.from(new Set(found.map(el => el.closest(up) || el)));
    }
    const v = view();
    const score = el => {
      const shown = visible(el);
      const exact = by === 'selector' ? 0 : (nameOf(el, roleOf(el)).toLowerCase() === (by === 'role' ? (name || '').toLowerCase() : q) ? 0 : 1);
      return [shown ? 0 : 1, exact, shown && inView(el.getBoundingClientRect(), v) ? 0 : 1];
    };
    const scored = hits.map((el, i) => ({ el, s: score(el), i }));
    scored.sort((a, b) => a.s[0] - b.s[0] || a.s[1] - b.s[1] || a.s[2] - b.s[2] || a.i - b.i);
    return scored.map(x => x.el);
  }

  function resolve(target) {
    if (typeof target !== 'string' || !target) throw new Error('no element given');
    if (target[0] === '@') {
      const w = refs.get(target.slice(1));
      const el = w && w.deref();
      if (!el) throw new Error('ref ' + target + ' is not known on this page (refs last until the next snapshot or navigation); take a new snapshot');
      if (!el.isConnected) throw new Error('ref ' + target + ' is no longer on the page; take a new snapshot');
      return el;
    }
    if (target.startsWith('text=')) return search('text', target.slice(5))[0] || null;
    if (target.startsWith('role=')) {
      const m = /^role=([\w-]+)(?:\s+(.+))?$/.exec(target);
      return m ? search('role', m[1], m[2])[0] || null : null;
    }
    if (target.startsWith('label=')) return search('label', target.slice(6))[0] || null;
    try { return document.querySelector(target); } catch (e) { throw new Error('bad selector ' + JSON.stringify(target) + ': ' + e.message); }
  }

  function need(target) {
    const el = resolve(target);
    if (!el) throw new Error('nothing on the page matches ' + target);
    return el;
  }

  // For checks: a stale ref counts as absent.
  function soft(target) {
    try { return resolve(target); } catch (e) { if (target[0] === '@') return null; throw e; }
  }

  function editable(el) {
    if (el.disabled || el.readOnly) return false;
    if (el.isContentEditable) return true;
    if (el.tagName === 'TEXTAREA' || el.tagName === 'SELECT') return true;
    return el.tagName === 'INPUT' && !BUTTON_TYPES.concat(['checkbox', 'radio', 'range', 'color', 'hidden']).includes((el.type || '').toLowerCase());
  }

  function center(el) {
    el.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
    const r = el.getBoundingClientRect();
    return { x: r.left + r.width / 2, y: r.top + r.height / 2, rect: [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)] };
  }

  function click(a) {
    const el = need(a.target);
    const c = center(el);
    const top = document.elementFromPoint(c.x, c.y);
    const inside = !!top && (top === el || el.contains(top));
    const at = inside ? top : el;
    const base = { bubbles: true, cancelable: true, composed: true, view: window, clientX: c.x, clientY: c.y, screenX: c.x, screenY: c.y, button: 0 };
    const ptr = Object.assign({ pointerId: 1, pointerType: 'touch', isPrimary: true, width: 1, height: 1 }, base);
    try { at.dispatchEvent(new PointerEvent('pointerdown', Object.assign({ buttons: 1 }, ptr))); } catch (e) { /* no PointerEvent */ }
    at.dispatchEvent(new MouseEvent('mousedown', Object.assign({ buttons: 1 }, base)));
    if (typeof el.focus === 'function') el.focus({ preventScroll: true });
    try { at.dispatchEvent(new PointerEvent('pointerup', ptr)); } catch (e) { /* no PointerEvent */ }
    at.dispatchEvent(new MouseEvent('mouseup', base));
    at.dispatchEvent(new MouseEvent('click', base));
    return { element: describe(el), covered: inside || !top ? null : describe(top), rect: c.rect };
  }

  function fill(a) {
    const el = need(a.target);
    const text = String(a.text);
    center(el);
    if (!editable(el)) throw new Error(describe(el) + ' is not an editable field' + (el.disabled ? ' (disabled)' : el.readOnly ? ' (read-only)' : ''));
    if (typeof el.focus === 'function') el.focus({ preventScroll: true });
    if (el.tagName === 'SELECT') {
      const o = Array.from(el.options).find(o => o.value === text || clean(o.text) === clean(text))
        || Array.from(el.options).find(o => clean(o.text).toLowerCase().includes(clean(text).toLowerCase()));
      if (!o) throw new Error('no option ' + JSON.stringify(text) + ' in ' + describe(el));
      el.value = o.value;
      el.dispatchEvent(new Event('input', { bubbles: true }));
      el.dispatchEvent(new Event('change', { bubbles: true }));
      return { element: describe(el), value: clean(o.text) };
    }
    if (el.isContentEditable) {
      el.textContent = text;
      el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text }));
      return { element: describe(el), value: clean(el.innerText, 200) };
    }
    const proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value').set;
    try { el.dispatchEvent(new InputEvent('beforeinput', { bubbles: true, cancelable: true, inputType: 'insertText', data: text })); } catch (e) { /* old engine */ }
    setter.call(el, text);
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    const masked = (el.type || '').toLowerCase() === 'password';
    return { element: describe(el), value: masked ? '••••' : clean(el.value, 200) };
  }

  function attrs(el) {
    const out = {};
    for (const at of Array.from(el.attributes)) out[at.name] = at.value.length > 500 ? at.value.slice(0, 499) + '…' : at.value;
    const role = roleOf(el);
    const node = { tag: el.tagName.toLowerCase(), role, name: nameOf(el, role), attributes: out, visible: visible(el), rect: rectOf(el) };
    state(el, node, role);
    return node;
  }

  function get(a) {
    if (a.what === 'url') return location.href;
    if (a.what === 'title') return document.title;
    const el = need(a.target);
    if (a.what === 'attrs') return attrs(el);
    if (a.what === 'value') return 'value' in el ? el.value : (el.isContentEditable ? el.innerText : null);
    if ((el.tagName === 'INPUT' || el.tagName === 'TEXTAREA') && !BUTTON_TYPES.includes((el.type || '').toLowerCase())) {
      return (el.type || '').toLowerCase() === 'password' ? (el.value ? '••••' : '') : el.value;
    }
    if (el.tagName === 'SELECT') { const o = el.selectedOptions && el.selectedOptions[0]; return o ? o.text : ''; }
    const t = el.innerText !== undefined ? el.innerText : el.textContent;
    return String(t || '').trim().slice(0, 200000);
  }

  function check(a) {
    const el = soft(a.target);
    switch (a.check) {
      case 'exists': return !!el;
      case 'absent': return !el;
      case 'visible': return !!el && visible(el);
      case 'hidden': return !el || !visible(el);
      case 'editable': return !!el && editable(el);
      case 'checked': return !!el && (el.checked === true || el.getAttribute('aria-checked') === 'true');
      case 'focused': return !!el && document.activeElement === el;
      case 'text': {
        if (!el) return false;
        const t = ('value' in el && el.tagName !== 'BUTTON' && el.tagName !== 'LI') ? String(el.value) : (el.innerText || el.textContent || '');
        return clean(t).toLowerCase().includes(clean(a.value).toLowerCase());
      }
    }
    throw new Error('unknown check ' + a.check);
  }

  function find(a) {
    const hits = search(a.by, a.query, a.name);
    const shown = hits.slice(0, a.limit || 10).map(el => {
      const role = roleOf(el);
      const node = { ref: remember(el), role: role || el.tagName.toLowerCase(), name: nameOf(el, role), visible: visible(el), rect: rectOf(el) };
      state(el, node, role);
      return node;
    });
    let action = null;
    if (shown.length && a.action === 'click') action = click({ target: '@' + shown[0].ref });
    else if (shown.length && a.action === 'fill') action = fill({ target: '@' + shown[0].ref, text: a.text });
    return { count: hits.length, matches: shown, action };
  }

  function metrics() {
    const d = document.documentElement;
    const v = view();
    return { innerWidth, innerHeight, scrollWidth: Math.max(d.scrollWidth, document.body ? document.body.scrollWidth : 0),
      scrollHeight: Math.max(d.scrollHeight, document.body ? document.body.scrollHeight : 0), scrollX, scrollY,
      dpr: devicePixelRatio, viewport: v, url: location.href, title: document.title, readyState: document.readyState,
      visibility: document.visibilityState };
  }

  function locate(a) {
    const el = need(a.target);
    const c = center(el);
    const top = document.elementFromPoint(c.x, c.y);
    return { element: describe(el), x: c.x, y: c.y, rect: c.rect, covered: !top || top === el || el.contains(top) ? null : describe(top),
      metrics: metrics() };
  }

  const ops = { snapshot, click, fill, get, check, find, metrics, locate };
  return {
    run(a) {
      try {
        const f = ops[a.op];
        if (!f) throw new Error('unknown operation ' + a.op);
        return { ok: true, value: f(a) };
      } catch (e) {
        return { ok: false, error: String(e && e.message || e) };
      }
    },
  };
}
