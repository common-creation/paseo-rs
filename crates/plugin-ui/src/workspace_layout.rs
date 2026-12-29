//! `workspaceLayout` and the params of workspace panels (`workspace_layout.js`).
use boa_engine::object::JsObject;
use boa_engine::{Context, JsResult, JsString, JsValue, NativeFunction, Source, js_string};
use std::collections::BTreeMap;

use crate::host::{
    HostStateHandle, emit_console, plugin_error, shallow_equal_values_of, type_error, use_effect,
    use_ref, use_state,
};
use crate::types::{ConsoleStream, LayoutCommand, LayoutError, PanelLaunch, PanelRenderInput};

/// The exports of `workspace_layout.js`, one set per runtime.
pub(crate) fn exports(context: &mut Context) -> JsResult<JsObject> {
    let state = HostStateHandle::get(context)?;
    if let Some(exports) = state.0.borrow().layout_exports.clone() {
        return Ok(exports);
    }
    let invalid = || type_error("invalid workspace layout factory");
    type Native = fn(&JsValue, &[JsValue], &mut Context) -> JsResult<JsValue>;
    let native = |native: Native, context: &mut Context| -> JsValue {
        NativeFunction::from_copy_closure(native)
            .to_js_function(context.realm())
            .into()
    };
    let mut args = Vec::new();
    for function in [
        use_ref as Native,
        use_state,
        use_effect,
        shallow_equal_values_of,
    ] {
        args.push(native(function, context));
    }
    args.push(JsString::from(state.0.borrow().plugin_id.as_str()).into());
    for function in [definition as Native, read, send, warn] {
        args.push(native(function, context));
    }
    let exports = context
        .eval(Source::from_bytes(include_str!("workspace_layout.js")))?
        .as_callable()
        .ok_or_else(invalid)?
        .call(&JsValue::undefined(), &args, context)?
        .as_object()
        .ok_or_else(invalid)?;
    state.0.borrow_mut().layout_exports = Some(exports.clone());
    Ok(exports)
}

fn call(name: &str, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    exports(context)?
        .get(JsString::from(name), context)?
        .as_callable()
        .ok_or_else(|| type_error("invalid workspace layout factory"))?
        .call(&JsValue::undefined(), args, context)
}

fn text(args: &[JsValue], index: usize) -> String {
    let text = args.get(index).and_then(JsValue::as_string);
    text.map(|text| text.to_std_string_escaped())
        .unwrap_or_default()
}

/// The handle of one workspace, the same each time.
pub(crate) fn handle(workspace_id: &str, context: &mut Context) -> JsResult<JsValue> {
    call("layout", &[JsString::from(workspace_id).into()], context)
}

/// Tells the listeners of the plugin that the host arranged a workspace.
pub(crate) fn changed(context: &mut Context) -> JsResult<()> {
    if HostStateHandle::get(context)?
        .0
        .borrow()
        .layout_exports
        .is_none()
    {
        return Ok(());
    }
    call("changed", &[], context).map(drop)
}

/// What a registration says about its params, for `workspace_layout.js`.
pub(crate) fn define(
    source: &JsObject,
    id: &str,
    panel_context: &str,
    context: &mut Context,
) -> JsResult<JsObject> {
    let schema = source.get(js_string!("params"), context)?;
    if !schema.is_undefined() {
        let parses = match schema.as_object() {
            Some(schema) => schema.get(js_string!("safeParse"), context)?.is_callable(),
            None => false,
        };
        if !parses {
            let message = format!("Workspace panel {id} has invalid params schema");
            return Err(plugin_error(message));
        }
    }
    let identity = source.get(js_string!("identity"), context)?;
    if !identity.is_undefined() && !identity.is_callable() {
        let message = format!("Workspace panel {id} has invalid identity function");
        return Err(plugin_error(message));
    }
    let panel = JsObject::with_object_proto(context.intrinsics());
    for (name, value) in [
        ("id", JsString::from(id).into()),
        ("context", JsString::from(panel_context).into()),
        ("schema", schema),
        ("identity", identity),
    ] {
        panel.create_data_property_or_throw(JsString::from(name), value, context)?;
    }
    Ok(panel)
}

/// Where the panel can be, once its registration told.
pub(crate) fn define_locations(
    panel: &JsObject,
    locations: &[String],
    context: &mut Context,
) -> JsResult<()> {
    let locations = JsValue::from_json(&serde_json::json!(locations), context)?;
    panel.create_data_property_or_throw(js_string!("locations"), locations, context)?;
    Ok(())
}

/// The tab that `params` open, or nothing when the panel does not accept them.
pub(crate) fn resolve(
    panel: &JsObject,
    params: JsValue,
    context: &mut Context,
) -> JsResult<Option<PanelLaunch>> {
    let resolved = call("resolve", &[panel.clone().into(), params], context)?;
    if resolved.is_null() {
        return Ok(None);
    }
    let resolved = resolved.to_json(context)?.unwrap_or_default();
    serde_json::from_value(resolved)
        .map(Some)
        .map_err(|error| type_error(error.to_string()))
}

/// What a panel of the plugin makes of the params another one opens it with.
pub(crate) fn resolve_for(
    panel_id: &str,
    params: &crate::PanelParams,
    context: &mut Context,
) -> JsResult<Option<crate::ResolvedPanel>> {
    let (panel, locations) = {
        let state = HostStateHandle::get(context)?;
        let state = state.0.borrow();
        let panel = state.panel_definitions.get(panel_id).cloned();
        let registered = state.workspace_panels.get(panel_id);
        let Some((panel, registered)) = panel.zip(registered) else {
            return Ok(None);
        };
        (panel, registered.metadata.locations.clone())
    };
    let params = JsValue::from_json(&serde_json::json!(params), context)?;
    let launch = resolve(&panel, params, context)?;
    Ok(Some(crate::ResolvedPanel { launch, locations }))
}

/// Gives a panel its `params`, checked by its schema, and its `revision`.
pub(crate) fn extend_props(
    props: &JsObject,
    panel_id: &str,
    input: &PanelRenderInput,
    context: &mut Context,
) -> JsResult<()> {
    let state = HostStateHandle::get(context)?;
    let panel = state.0.borrow().panel_definitions.get(panel_id).cloned();
    let Some(panel) = panel else {
        return Ok(());
    };
    let params = JsValue::from_json(&serde_json::json!(input.tab.params), context)?;
    let agent = input.agent_id.as_deref();
    let agent = agent.map_or_else(JsValue::undefined, |id| JsString::from(id).into());
    let params = call("propsParams", &[panel.into(), params, agent], context)?;
    if params.is_null() {
        return Err(plugin_error("This plugin panel is unavailable.".to_owned()));
    }
    props.create_data_property_or_throw(js_string!("params"), params, context)?;
    let revision = input.tab.revision as f64;
    props.create_data_property_or_throw(js_string!("revision"), revision, context)?;
    Ok(())
}

fn definition(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let id = text(args, 0);
    let state = HostStateHandle::get(context)?;
    let state = state.0.borrow();
    let panel = state.panel_definitions.get(&id);
    let panel = panel.filter(|_| state.workspace_panels.contains_key(&id));
    Ok(panel.map_or_else(JsValue::undefined, |panel| panel.clone().into()))
}

/// The arrangement of a workspace as JSON. Nothing when it is still the one of the revision, and
/// null when the client does not know the workspace.
fn read(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let host = HostStateHandle::get(context)?.0.borrow().host.clone();
    let Some(layout) = host.workspace_layout(&text(args, 0)) else {
        return Ok(JsValue::null());
    };
    let known = args.get(1).and_then(JsValue::as_number);
    if known == Some(layout.revision as f64) {
        return Ok(JsValue::undefined());
    }
    let layout = serde_json::to_string(&*layout).map_err(|e| type_error(e.to_string()))?;
    Ok(JsString::from(layout).into())
}

fn send(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    let command: LayoutCommand = serde_json::from_str(&text(args, 1))
        .map_err(|error| type_error(format!("invalid workspace layout command: {error}")))?;
    let host = HostStateHandle::get(context)?.0.borrow().host.clone();
    let reply = match host.arrange_workspace(&text(args, 0), command) {
        Ok(location) => serde_json::json!({ "location": location }),
        Err(LayoutError::Unavailable) => serde_json::json!({ "unavailable": true }),
        Err(LayoutError::Rejected(message)) => serde_json::json!({ "error": message }),
    };
    Ok(JsString::from(reply.to_string()).into())
}

fn warn(_: &JsValue, args: &[JsValue], context: &mut Context) -> JsResult<JsValue> {
    emit_console(args, ConsoleStream::Stderr, context)
}

/// The panels' definitions by their id.
pub(crate) type PanelDefinitions = BTreeMap<String, JsObject>;
