// RabbitHole WPT runner: test_driver automation. Requests go to the runner
// as console lines ("@@TD@@{json}"); it performs them with the engine's
// input pipeline (trusted pointer and key events) and settles the promise
// through __rhTestDriverDone(id, error).
(function () {
  "use strict";
  const internal = window.test_driver_internal;
  if (!internal) return;
  const pending = new Map();
  let seq = 0;
  // A browsing context can navigate while WebDriver has a pending request.
  const realm = Math.random().toString(36).slice(2);
  self.__rhTestDriverRealm = realm;
  function contextPath(win) {
    const path = [];
    // A popup is its own top-level context; its frame id roots the path.
    const aux = typeof self.__rhAuxRoot === "function" ? self.__rhAuxRoot(win) : -1;
    if (aux >= 0) path.push({ aux });
    while (win !== win.top) {
      const parent = win.parent;
      let i = 0;
      while (i < parent.length && parent.frames[i] !== win) ++i;
      if (i === parent.length) throw new Error("Browsing context was removed");
      path.splice(aux >= 0 ? 1 : 0, 0, i);
      win = parent;
    }
    return path;
  }

  // Same-origin WindowProxy reads in RabbitHole can copy data and call a
  // global function. They cannot copy test_driver, an object of functions.
  // Expose the caller's WebDriver client for documents that loaded their
  // own vendor script, with actions addressed to the requested context.
  document.addEventListener("load", function (event) {
    const frame = event.target;
    if (frame.localName !== "iframe" && frame.localName !== "frame") return;
    const win = frame.contentWindow;
    if (!win || !win.document || !win.__rhTestDriverRealm) return;
    const installed = win.__rhTestDriverRealm;
    const client = Object.create(self.test_driver);
    if (self.test_driver.Actions) {
      client.Actions = class extends self.test_driver.Actions {
        constructor(...args) { super(...args); this.setContext(win); }
      };
    }
    client.action_sequence = (actions, context) => internal.action_sequence(actions, context || win);
    Object.defineProperty(win, "test_driver", {
      configurable: true,
      get() { return win.document && win.__rhTestDriverRealm === installed ? client : undefined; },
    });
  }, true);
  self.__rhTestDriverDone = function (id, error, value) {
    const p = pending.get(id);
    if (!p) return;
    pending.delete(id);
    if (error) p.reject(new Error(error)); else p.resolve(value === null ? undefined : value);
  };
  function request(action, data, target = self) {
    const id = ++seq;
    return new Promise(function (resolve, reject) {
      pending.set(id, { resolve: resolve, reject: reject });
      console.log("@@TD@@" + JSON.stringify(Object.assign({ id, action, sender: contextPath(self), realm, target: contextPath(target), targetRealm: target.__rhTestDriverRealm }, data)));
    });
  }
  function inViewCenter(el) {
    const view = el.ownerDocument.defaultView;
    const rects = Array.from(el.getClientRects());
    const rect = rects.find(r => r.width !== 0 && r.height !== 0) || rects[0];
    if (!rect || !view) throw new Error("Element origin has no client rectangle");
    const left = Math.max(0, rect.left);
    const right = Math.min(view.innerWidth, rect.right);
    const top = Math.max(0, rect.top);
    const bottom = Math.min(view.innerHeight, rect.bottom);
    return { x: Math.floor((left + right) / 2), y: Math.floor((top + bottom) / 2) };
  }
  internal.in_automation = true;
  // WebDriver cookie commands on the context's associated cookies.
  internal.delete_all_cookies = function (context) {
    return request("delete_all_cookies", {}, context || self);
  };
  internal.get_all_cookies = function (context) {
    return request("get_all_cookies", {}, context || self);
  };
  internal.get_named_cookie = function (name, context) {
    return request("get_named_cookie", { name: String(name) }, context || self);
  };
  // The user's decision for a permission (descriptor.name) in this profile.
  internal.set_permission = function (params, context) {
    return request("set_permission", { name: String(params.descriptor && params.descriptor.name), state: String(params.state) }, context || self);
  };
  // The browser window is minimized (the page becomes hidden) or restored.
  internal.minimize_window = function (context) {
    return request("window_state", { hidden: true }, context || self).then(() => ({ x: 0, y: 0, width: 800, height: 600, state: "minimized" }));
  };
  internal.restore_window = function (context) {
    return request("window_state", { hidden: false }, context || self).then(() => ({ x: 0, y: 0, width: 800, height: 600, state: "normal" }));
  };
  // Resizing the window shows it again (restoring a minimized one).
  internal.set_window_rect = function (rect, context) {
    return request("window_state", { hidden: false }, context || self).then(() => undefined);
  };
  internal.click = async function (element, coords) {
    const c = coords || inViewCenter(element);
    return request("click", { x: c.x, y: c.y }, element.ownerDocument.defaultView);
  };
  internal.send_keys = function (element, keys) {
    try { element.focus(); } catch (e) {}
    return request("keys", { keys: String(keys) }, element.ownerDocument.defaultView);
  };
  // WebDriver actions: element origins become viewport coordinates here.
  internal.action_sequence = async function (actions, context) {
    const sources = (actions || []).map(function (src) {
      return {
        type: src.type,
        id: src.id,
        parameters: src.parameters,
        actions: (src.actions || []).map(function (a) {
          const out = Object.assign({}, a);
          if (a.type === "pointerMove" || a.type === "scroll") {
            let x = a.x || 0, y = a.y || 0;
            if (a.origin && typeof a.origin === "object" && a.origin.getClientRects) {
              const c = inViewCenter(a.origin);
              x += c.x; y += c.y;
              out.origin = "viewport";
            } else if (a.origin === "pointer") {
              out.origin = "pointer";
            } else {
              out.origin = "viewport";
            }
            out.x = x; out.y = y;
          }
          return out;
        }),
      };
    });
    return request("actions", { sources: sources }, context || self);
  };
})();
