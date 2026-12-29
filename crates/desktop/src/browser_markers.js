// Port of upstream `buildAnnotationMarkerScript`: numbered badges over the elements attached to
// the next message. They follow the page as it scrolls, and take no clicks.
(markers => {
  if (window.__paseoAnnotationMarkers) {
    window.__paseoAnnotationMarkers.update(markers);
    return;
  }
  const host = document.createElement("div");
  host.style.cssText = "position:fixed;top:0;left:0;width:0;height:0;z-index:2147483646;pointer-events:none;";
  (document.body || document.documentElement).appendChild(host);
  let current = markers;
  let scheduled = false;
  function find(selector) {
    try {
      return document.querySelector(selector);
    } catch {
      return null;
    }
  }
  function reposition() {
    const badges = [];
    for (const [index, selector] of current) {
      const rect = find(selector)?.getBoundingClientRect();
      if (!rect || (rect.width === 0 && rect.height === 0)) continue;
      const badge = document.createElement("div");
      badge.textContent = String(index);
      badge.style.cssText = "position:fixed;min-width:18px;height:18px;padding:0 4px;border-radius:9px;background:#2563eb;color:#fff;font:600 11px/18px -apple-system,system-ui,sans-serif;text-align:center;box-shadow:0 1px 3px rgba(0,0,0,0.4);pointer-events:none;box-sizing:border-box;";
      badge.style.left = Math.max(0, rect.left) + "px";
      badge.style.top = Math.max(0, rect.top) + "px";
      badges.push(badge);
    }
    host.replaceChildren(...badges);
  }
  function schedule() {
    if (scheduled) return;
    scheduled = true;
    requestAnimationFrame(() => {
      scheduled = false;
      reposition();
    });
  }
  window.addEventListener("scroll", schedule, true);
  window.addEventListener("resize", schedule, true);
  window.__paseoAnnotationMarkers = {
    update(next) {
      current = next;
      schedule();
    },
    destroy() {
      window.removeEventListener("scroll", schedule, true);
      window.removeEventListener("resize", schedule, true);
      host.remove();
      window.__paseoAnnotationMarkers = null;
    }
  };
  reposition();
})
