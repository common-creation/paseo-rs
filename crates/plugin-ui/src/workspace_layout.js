// A plugin's handle on a workspace's panes and tabs, and what its panels accept, after upstream's
// `plugins/workspace-layout` and `plugins/workspace-panels/resolution.ts`.
((useRef, useState, useEffect, shallowEqual, ownId, definition, read, send, warn) => {
    class PluginWorkspaceUnavailableError extends Error {
        constructor(message = "The workspace is not available on this client.") {
            super(message);
            this.name = "PluginWorkspaceUnavailableError";
        }
    }
    const isObject = (value) =>
        value !== null && typeof value === "object" && !Array.isArray(value);

    /** The strings and finite numbers of `value`, or null when it has anything else. */
    function flat(value, omitAgentId) {
        if (!isObject(value)) return null;
        const cleaned = {};
        for (const [key, entry] of Object.entries(value)) {
            if (entry === undefined || (omitAgentId && key === "agentId")) continue;
            if (typeof entry !== "string" && !Number.isFinite(entry)) return null;
            cleaned[key] = entry;
        }
        return cleaned;
    }
    /** What a panel makes of its params, without their agent. One without a schema takes none. */
    function parse(panel, params) {
        const agent = panel.context === "agent";
        if (panel.schema === undefined) return Object.keys(params).length === 0 ? {} : null;
        const parsed = panel.schema.safeParse(params);
        return parsed.success ? flat(parsed.data, agent) : null;
    }
    const sameParams = (left, right) => {
        const keys = Object.keys(left);
        return keys.length === Object.keys(right).length
            && keys.every((key) => Object.is(left[key], right[key]));
    };

    /** The tab that `input` opens: its agent, the params to keep and its identity. */
    function resolve(panel, input) {
        if (!isObject(input)) return null;
        const agent = panel.context === "agent";
        let agentId;
        let params = input;
        if (agent) {
            agentId = typeof input.agentId === "string" ? input.agentId.trim() : "";
            if (!agentId) return null;
            params = { ...input };
            delete params.agentId;
        }
        const given = flat(params, agent);
        const parsed = given && parse(panel, params);
        if (!parsed) return null;
        // What the schema leaves alone the next time holds its defaults; a transform runs once.
        const again = parse(panel, parsed);
        const stored = again && sameParams(again, parsed) ? parsed : given;
        const target = { params: stored };
        if (agent) target.agentId = agentId;
        if (panel.identity !== undefined) {
            const identity = panel.identity;
            const key = identity(Object.freeze(agent ? { ...parsed, agentId } : { ...parsed }));
            if (typeof key !== "string")
                throw new Error(`Panel "${ownId}/${panel.id}" identity must return a string`);
            target.key = key;
        }
        return target;
    }

    const parsedParams = new WeakMap();
    /** The params a panel is drawn with. The same object while nothing changes. */
    function propsParams(panel, params, agentId) {
        const key = JSON.stringify([agentId, params]);
        const known = parsedParams.get(panel) ?? new Map();
        if (!known.has(key)) {
            if (known.size >= 64) known.clear();
            const parsed = parse(panel, params);
            known.set(key, parsed
                && Object.freeze(panel.context === "agent" ? { ...parsed, agentId } : parsed));
            parsedParams.set(panel, known);
        }
        return known.get(key);
    }

    const UNAVAILABLE = Object.freeze({
        panes: Object.freeze([]),
        tabs: Object.freeze([]),
        focusedPaneId: null,
        focusedTabId: null,
        explorer: Object.freeze({ visible: false }),
    });

    /** `next`, with everything of `previous` that it equals. */
    function keepEqual(previous, next) {
        if (Object.is(previous, next)) return previous;
        const lists = Array.isArray(previous) && Array.isArray(next);
        if (!lists && !(isObject(previous) && isObject(next))) return next;
        const keys = Object.keys(next);
        let same = keys.length === Object.keys(previous).length;
        const kept = lists ? [] : {};
        for (const key of keys) {
            kept[key] = keepEqual(previous[key], next[key]);
            same = same && Object.hasOwn(previous, key) && Object.is(kept[key], previous[key]);
        }
        return same ? previous : kept;
    }

    const ownPanel = (panelId) =>
        panelId.startsWith(`${ownId}/`) ? definition(panelId.slice(ownId.length + 1)) : undefined;

    /** The plugin knows its own panels better than the host. */
    function describe(tab) {
        const panel = ownPanel(tab.panelId);
        if (!panel) return tab;
        const { agentId, ...params } = tab.params;
        let parsed = null;
        try {
            parsed = propsParams(panel, panel.context === "agent" ? params : tab.params, agentId);
        } catch (error) {
            warn(`[WorkspaceLayout] Failed to parse params for "${tab.panelId}": ${error}`);
        }
        return { ...tab, params: parsed ?? tab.params, locations: [...panel.locations] };
    }

    const states = new Map();
    function get(workspaceId) {
        const known = states.get(workspaceId);
        // Nothing when it did not change, and null when the client does not know the workspace.
        const text = read(workspaceId, known ? known.revision : -1);
        if (text === undefined) return known.state;
        if (text === null) {
            states.delete(workspaceId);
            return UNAVAILABLE;
        }
        const { revision, ...published } = JSON.parse(text);
        const next = { ...published, tabs: published.tabs.map(describe) };
        const state = known ? keepEqual(known.state, next) : next;
        states.set(workspaceId, { revision, state });
        return state;
    }

    function command(workspaceId, input) {
        if (get(workspaceId) === UNAVAILABLE) throw new PluginWorkspaceUnavailableError();
        const reply = JSON.parse(send(workspaceId, JSON.stringify(input)));
        if (reply.unavailable) throw new PluginWorkspaceUnavailableError();
        if (reply.error !== undefined) throw new Error(reply.error);
        return reply.location;
    }

    function open(workspaceId, target, options) {
        if (get(workspaceId) === UNAVAILABLE) throw new PluginWorkspaceUnavailableError();
        const panelId = target.panelId.includes("/") ? target.panelId : `${ownId}/${target.panelId}`;
        const params = target.params ?? {};
        const input = {
            type: "open",
            panelId,
            intent: options?.intent ?? "reveal",
            placement: options?.placement ?? { type: "focused" },
        };
        const rejected = () => new Error(`Panel "${panelId}" does not accept these params`);
        if (panelId.startsWith(`${ownId}/`)) {
            const panel = ownPanel(panelId);
            if (!panel) throw new Error(`Panel "${panelId}" is not registered`);
            const resolved = resolve(panel, params);
            if (!resolved) throw rejected();
            Object.assign(input, resolved, { locations: panel.locations });
        } else {
            input.params = flat(params, false);
            if (!input.params) throw rejected();
        }
        return command(workspaceId, input);
    }

    function move(workspaceId, tabId, placement) {
        const tab = get(workspaceId).tabs.find((open) => open.id === tabId);
        const locations = tab && ownPanel(tab.panelId)?.locations;
        return command(workspaceId, { type: "move", tabId, placement, locations });
    }

    const listeners = new Set();
    /** The host arranged a workspace. */
    function changed() {
        for (const entry of [...listeners]) {
            if (!listeners.has(entry)) continue;
            const next = get(entry.workspaceId);
            if (next === entry.seen) continue;
            entry.seen = next;
            try {
                entry.listener({ type: "changed" });
            } catch (error) {
                warn(`[WorkspaceLayout] A listener failed: ${error}`);
            }
        }
    }

    const handles = new Map();
    /** One per workspace. No method reads `this`: plugins pass them around as plain functions. */
    function layout(workspaceId) {
        let handle = handles.get(workspaceId);
        if (handle) return handle;
        const simple = (type) => () => void command(workspaceId, { type });
        handle = Object.freeze({
            workspaceId,
            open: (target, options) => open(workspaceId, target, options),
            focus: (tabId) => void command(workspaceId, { type: "focus", tabId }),
            close: (tabId) => void command(workspaceId, { type: "close", tabId }),
            move: (tabId, placement) => move(workspaceId, tabId, placement),
            closePane: (paneId) => void command(workspaceId, { type: "closePane", paneId }),
            explorer: Object.freeze({
                show: simple("showExplorer"),
                hide: simple("hideExplorer"),
                toggle: simple("toggleExplorer"),
            }),
            get: () => get(workspaceId),
            subscribe(listener) {
                const entry = { workspaceId, listener, seen: get(workspaceId) };
                listeners.add(entry);
                return () => void listeners.delete(entry);
            },
        });
        handles.set(workspaceId, handle);
        return handle;
    }

    function useWorkspaceLayout(workspaceId, selector) {
        if (typeof workspaceId !== "string")
            throw new TypeError("useWorkspaceLayout requires a workspace id");
        const handle = layout(workspaceId);
        const selects = typeof selector === "function";
        const latest = useRef(null);
        const [, redraw] = useState(0);
        let selection;
        if (selects) {
            selection = selector(handle.get());
            const last = latest.current;
            if (last?.selects && shallowEqual(last.selection, selection))
                selection = last.selection;
        }
        latest.current = { selects, selector, selection };
        useEffect(() => {
            if (!selects) return undefined;
            const check = () => {
                const { selector, selection } = latest.current;
                if (!shallowEqual(selection, selector(handle.get()))) redraw((count) => count + 1);
            };
            const stop = handle.subscribe(check);
            // The layout may have changed since the render.
            check();
            return stop;
        }, [handle, selects]);
        return selects ? selection : handle;
    }

    return {
        PluginWorkspaceUnavailableError,
        useWorkspaceLayout,
        layout,
        changed,
        resolve,
        propsParams,
    };
})
