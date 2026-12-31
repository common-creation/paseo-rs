// The page of an `HtmlFrame` that is as high as its content does not scroll. As with a frame on the
// web, the wheel then scrolls what the frame is in, unless something in the page takes it.
addEventListener("wheel", (event) => {
  if (event.defaultPrevented || event.ctrlKey || !event.isTrusted || !event.deltaY) return;
  const root = document.documentElement;
  if (getComputedStyle(root).overflowY !== "hidden") return;
  for (let node = event.target; node instanceof Element && node !== root; node = node.parentElement) {
    if (!/auto|scroll/.test(getComputedStyle(node).overflowY)) continue;
    const left = event.deltaY < 0
      ? node.scrollTop
      : node.scrollHeight - node.clientHeight - node.scrollTop;
    if (left >= 1) return;
  }
  window.ipc.postMessage("__PREFIX__" + event.wheelDeltaY);
}, { passive: true });
