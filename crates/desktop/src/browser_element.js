// Port of upstream `buildElementSelectorScript`: the user hovers an outline over the page and
// the element they click is reported once. The host cancels it through `destroy`.
(token => {
  const report = value =>
    window.ipc.postMessage(JSON.stringify({ paseoElement: 1, token, ...value }));
  if (document.readyState === "loading" || !document.head || !document.documentElement) {
    report({ failed: "loading" });
    return;
  }
  window.__paseoSelector?.destroy();
  const root = document.documentElement;
  const style = document.createElement("style");
  style.textContent = `
.__paseo-hover { outline: 2px solid #3b82f6 !important; outline-offset: 2px !important; cursor: crosshair !important; }
.__paseo-select-mode, .__paseo-select-mode * { cursor: crosshair !important; user-select: none !important; -webkit-user-select: none !important; }
.__paseo-select-mode *, .__paseo-select-mode *::before, .__paseo-select-mode *::after { animation: none !important; transition: none !important; }
.__paseo-select-mode :is(button, input, select, textarea):disabled { pointer-events: none !important; }
.__paseo-select-mode iframe, .__paseo-select-mode video, .__paseo-select-mode audio { pointer-events: none !important; }
.__paseo-hover-label { position: fixed; z-index: 2147483647; pointer-events: none; max-width: 360px; padding: 4px 8px; border-radius: 6px; background: rgba(24,24,27,0.96); color: #fff; font: 500 11px/1.45 ui-monospace,SFMono-Regular,Menlo,monospace; box-shadow: 0 2px 10px rgba(0,0,0,0.35); white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
.__paseo-tag { color: #93c5fd; }
.__paseo-id { color: #fca5a5; }
.__paseo-cls { color: #fcd34d; }
.__paseo-comp { color: #86efac; margin-left: 6px; }
.__paseo-dim { color: #a1a1aa; margin-left: 6px; }`;
  document.head.appendChild(style);
  root.classList.add("__paseo-select-mode");
  const label = document.createElement("div");
  label.className = "__paseo-hover-label";
  label.style.display = "none";
  root.appendChild(label);
  let last = null;

  function reactSource(element) {
    for (const key of Object.keys(element)) {
      if (!key.startsWith("__reactFiber$") && !key.startsWith("__reactInternalInstance$")) continue;
      let fiber = element[key];
      while (fiber) {
        const source = fiber._debugSource;
        if (source) {
          const type = fiber.type;
          const name = typeof type === "string" ? type : type?.displayName || type?.name;
          return {
            fileName: source.fileName || null,
            lineNumber: source.lineNumber || null,
            columnNumber: source.columnNumber || null,
            componentName: name || null
          };
        }
        fiber = fiber._debugOwner || fiber.return;
      }
    }
    return null;
  }
  function describe(element) {
    const parts = [["tag", element.tagName.toLowerCase()]];
    if (element.id) parts.push(["id", "#" + element.id]);
    const classes = Array.from(element.classList)
      .slice(0, 2)
      .filter(name => !name.startsWith("__paseo"))
      .map(name => "." + name)
      .join("");
    if (classes) parts.push(["cls", classes]);
    const component = reactSource(element)?.componentName;
    if (component) parts.push(["comp", "<" + component + ">"]);
    const rect = element.getBoundingClientRect();
    parts.push(["dim", Math.round(rect.width) + "×" + Math.round(rect.height)]);
    label.replaceChildren(
      ...parts.map(([kind, text]) => {
        const span = document.createElement("span");
        span.className = "__paseo-" + kind;
        span.textContent = text;
        return span;
      })
    );
    return rect;
  }
  function place(rect, event) {
    const width = label.offsetWidth || 0;
    const height = label.offsetHeight || 0;
    let top = rect.top - height - 6;
    if (top < 4) top = rect.bottom + 6;
    if (top + height > window.innerHeight - 4) top = Math.max(4, event.clientY - height - 6);
    let left = rect.left;
    if (left + width > window.innerWidth - 4) left = window.innerWidth - width - 4;
    label.style.top = Math.round(top) + "px";
    label.style.left = Math.round(Math.max(4, left)) + "px";
  }
  function selectorOf(element) {
    const id = node => "#" + (window.CSS?.escape ? window.CSS.escape(node.id) : node.id);
    const path = [];
    for (let node = element; node && node.nodeType === 1; node = node.parentElement) {
      if (node.id) {
        path.unshift(id(node));
        break;
      }
      let nth = 1;
      for (let peer = node.previousElementSibling; peer; peer = peer.previousElementSibling) {
        if (peer.tagName === node.tagName) nth++;
      }
      path.unshift(node.tagName.toLowerCase() + (nth > 1 ? ":nth-of-type(" + nth + ")" : ""));
    }
    return path.join(" > ");
  }
  function parentChain(element) {
    const chain = [];
    for (let node = element.parentElement; node && chain.length < 5; node = node.parentElement) {
      const classes = Array.from(node.classList)
        .filter(name => !name.startsWith("__paseo"))
        .slice(0, 2)
        .map(name => "." + name)
        .join("");
      chain.push(node.tagName.toLowerCase() + (node.id ? "#" + node.id : "") + classes);
    }
    return chain;
  }
  function styles(element) {
    const computed = window.getComputedStyle(element);
    const picked = {};
    for (const name of ["display", "position", "color", "background-color", "font-size"]) {
      const value = computed.getPropertyValue(name);
      if (value && !["none", "normal", "auto", "0px", "rgba(0, 0, 0, 0)"].includes(value)) {
        picked[name] = value;
      }
    }
    return picked;
  }
  function unmark() {
    last?.classList.remove("__paseo-hover");
    // Do not report a class attribute the page did not have.
    if (last?.getAttribute("class") === "") last.removeAttribute("class");
    last = null;
  }
  function block(event) {
    event.preventDefault();
    event.stopPropagation();
    event.stopImmediatePropagation();
  }
  function onMove(event) {
    event.preventDefault();
    event.stopPropagation();
    unmark();
    const element = event.target;
    if (!(element instanceof Element)) return;
    element.classList.add("__paseo-hover");
    last = element;
    try {
      const rect = describe(element);
      label.style.display = "block";
      place(rect, event);
    } catch {
      label.style.display = "none";
    }
  }
  function onClick(event) {
    block(event);
    const element = event.target;
    if (!(element instanceof Element)) return;
    destroy();
    const rect = element.getBoundingClientRect();
    report({
      element: {
        tag: element.tagName.toLowerCase(),
        text: (element.innerText || "").substring(0, 500),
        selector: selectorOf(element),
        url: location.href,
        outerHTML: element.outerHTML.substring(0, 2000),
        computedStyles: styles(element),
        boundingRect: {
          x: Math.round(rect.x),
          y: Math.round(rect.y),
          width: Math.round(rect.width),
          height: Math.round(rect.height)
        },
        reactSource: reactSource(element),
        parentChain: parentChain(element)
      }
    });
  }
  function onKey(event) {
    if (event.key !== "Escape") return;
    block(event);
    destroy();
    report({ cancelled: true });
  }
  const listeners = [["mousemove", onMove], ["click", onClick], ["keydown", onKey]].concat(
    ["mousedown", "mouseup", "auxclick", "pointerdown", "pointerup", "touchstart", "touchend", "focus", "submit"]
      .map(type => [type, block])
  );
  function destroy() {
    for (const [type, listener] of listeners) document.removeEventListener(type, listener, true);
    root.classList.remove("__paseo-select-mode");
    if (root.getAttribute("class") === "") root.removeAttribute("class");
    unmark();
    label.remove();
    style.remove();
    window.__paseoSelector = null;
  }
  for (const [type, listener] of listeners) document.addEventListener(type, listener, true);
  window.__paseoSelector = { destroy };
})
