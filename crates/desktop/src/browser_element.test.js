// Run with the page script prepended as `start` by the Rust test.
const assert = require("node:assert/strict");

class Element {
  constructor(tagName, parentElement = null) {
    Object.assign(this, { tagName, parentElement, id: "", nodeType: 1, style: {}, children: [] });
    this.names = new Set();
    this.classList = {
      add: name => this.names.add(name),
      remove: name => this.names.delete(name),
      [Symbol.iterator]: () => this.names[Symbol.iterator]()
    };
    parentElement?.appendChild(this);
  }
  appendChild(child) { this.children.push(child); child.owner = this; }
  replaceChildren(...children) { this.children = children; }
  remove() { this.owner.children = this.owner.children.filter(child => child !== this); }
  get previousElementSibling() {
    const peers = this.parentElement?.children ?? [];
    return peers[peers.indexOf(this) - 1] ?? null;
  }
  getAttribute() { return [...this.names].join(" "); }
  removeAttribute() {}
  getBoundingClientRect() { return { x: 1.4, y: 2.6, left: 1, top: 2, bottom: 22, width: 80, height: 20 }; }
  get outerHTML() { return `<${this.tagName.toLowerCase()} class="${this.getAttribute()}">`; }
}
const root = new Element("HTML");
const head = new Element("HEAD", root);
const body = new Element("BODY", root);
new Element("BUTTON", body);
const button = new Element("BUTTON", body);
button.names.add("primary");
button.innerText = "Save";
button.__reactFiber$x = {
  return: { type: { name: "Form" }, _debugSource: { fileName: "form.tsx", lineNumber: 7 } }
};

const listeners = new Map();
const document = {
  readyState: "loading",
  documentElement: root,
  head,
  createElement: tag => new Element(tag),
  addEventListener: (type, listener) => listeners.set(type, listener),
  removeEventListener: (type, listener) => {
    if (listeners.get(type) === listener) listeners.delete(type);
  }
};
const reports = [];
const location = { href: "https://example.com/form" };
const window = {
  ipc: { postMessage: body => reports.push(JSON.parse(body)) },
  getComputedStyle: () => ({ getPropertyValue: name => (name === "display" ? "flex" : "none") }),
  innerWidth: 800,
  innerHeight: 600
};
function fire(type, fields) {
  let stopped = false;
  const stop = () => { stopped = true; };
  listeners.get(type)({
    preventDefault() {}, stopPropagation: stop, stopImmediatePropagation: stop, ...fields
  });
  return stopped;
}

start("a");
assert.deepEqual(reports.splice(0), [{ paseoElement: 1, token: "a", failed: "loading" }]);
assert.equal(listeners.size, 0);

document.readyState = "complete";
start("b");
fire("mousemove", { target: button, clientX: 5, clientY: 5 });
assert.ok(button.names.has("__paseo-hover"));
const label = root.children.at(-1);
assert.deepEqual(label.children.map(part => part.textContent), ["button", ".primary", "<Form>", "80×20"]);
assert.ok(fire("mousedown", { target: button }), "the page does not hear the press");
fire("click", { target: button });
assert.deepEqual(reports.splice(0), [{
  paseoElement: 1,
  token: "b",
  element: {
    tag: "button",
    text: "Save",
    selector: "html > body > button:nth-of-type(2)",
    url: location.href,
    outerHTML: '<button class="primary">',
    computedStyles: { display: "flex" },
    boundingRect: { x: 1, y: 3, width: 80, height: 20 },
    reactSource: { fileName: "form.tsx", lineNumber: 7, columnNumber: null, componentName: "Form" },
    parentChain: ["body", "html"]
  }
}]);
assert.equal(listeners.size, 0);
assert.deepEqual([root.children, head.children, root.names.size], [[head, body], [], 0]);

start("c");
fire("keydown", { key: "a" });
fire("keydown", { key: "Escape" });
assert.deepEqual(reports, [{ paseoElement: 1, token: "c", cancelled: true }]);
