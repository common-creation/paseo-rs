//! The coding plan of the host's Z.ai key (upstream `plugins/zai-usage-source`).

use std::path::PathBuf;

use paseo_protocol::AvailableUsageReport;
use serde::Deserialize;
use serde_json::{Value, json};

use super::builtin::{LoginScope, UsageHost};
use super::key_store::{KeyStore, first_account, host_keys};
use super::vendor::{Report, detail, get, no_quota, read, rejected, text};

const API: &str = "Z.ai usage API";
const MODEL_PROVIDERS: [&str; 4] = ["zai", "zai-coding-plan", "zhipuai", "zhipuai-coding-plan"];

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    data: Option<Vec<Subscription>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Subscription {
    #[serde(default, deserialize_with = "text")]
    product_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    status: Option<String>,
    #[serde(default, deserialize_with = "text")]
    purchase_time: Option<String>,
    #[serde(default, deserialize_with = "text")]
    valid: Option<String>,
}

pub(super) fn discover(host: &dyn UsageHost, scope: &LoginScope) -> Value {
    if !scope.runs("zai", &MODEL_PROVIDERS) {
        return json!([]);
    }
    // The first is that of the `glm-acp-agent` CLI, which also writes the file.
    let names = ["Z_AI_API_KEY", "ZAI_API_KEY", "GLM_API_KEY"];
    let mut stores = host_keys(host, scope, &names);
    let config = scope.variable("XDG_CONFIG_HOME").map(PathBuf::from);
    if let Some(config) = config.or_else(|| Some(scope.home.as_ref()?.join(".config"))) {
        let path = config.join("glm-acp-agent").join("credentials.json");
        stores.push(KeyStore::file("file", &path));
    }
    first_account(host, stores, file_token)
}

fn file_token(text: &str) -> Option<String> {
    let credentials: Value = serde_json::from_str(text).ok()?;
    credentials["z_ai_api_key"].as_str().map(str::to_owned)
}

pub(super) fn fetch(host: &dyn UsageHost, input: Value) -> Report {
    let token = KeyStore::parse(input)?
        .token(host, file_token)
        .ok_or("Z.ai login store no longer exists")?;
    let url = "https://api.z.ai/api/biz/subscription/list";
    let answer: Value = get(host, API, url, &token, &[], None)?;
    // A refused key comes with the status 200.
    if answer["success"] == false
        && let Some(code @ (401 | 403)) = answer["code"].as_u64()
    {
        return Err(rejected(code as u16, None));
    }
    let answer: Answer = read(API, answer)?;
    let plan = answer.data.into_iter().flatten().next();
    let plan = plan.ok_or_else(|| no_quota("No active coding plan"))?;
    let details = [
        ("status", "Status", plan.status),
        ("valid", "Valid", plan.valid),
        ("purchase_time", "Purchased", plan.purchase_time),
    ];
    let details = details.into_iter().filter_map(|(id, label, value)| {
        let value = value.filter(|value| !value.is_empty())?;
        Some(detail(id, label, value))
    });
    Ok(AvailableUsageReport {
        plan_label: plan.product_name.filter(|name| !name.is_empty()),
        balances: Some(Vec::new()),
        details: Some(details.collect()),
        ..AvailableUsageReport::default()
    })
}

#[cfg(test)]
mod tests {
    use super::super::builtin::BuiltinSource::Zai;
    use super::super::testing::Machine;
    use super::*;

    #[test]
    fn the_key_comes_from_the_environment_or_the_cli() {
        let mut machine = Machine::new();
        assert!(machine.accounts(Zai).is_empty());
        let credentials = json!({"z_ai_api_key": "file-key"}).to_string();
        machine.write(".config/glm-acp-agent/credentials.json", &credentials);
        let locator = |machine: &Machine| {
            let accounts = machine.accounts(Zai);
            accounts[0]["input"]["locator"].as_str().unwrap().to_owned()
        };
        let default = machine.path(".config/glm-acp-agent/credentials.json");
        assert_eq!(locator(&machine), default);
        machine.write("xdg/glm-acp-agent/credentials.json", &credentials);
        machine.set("XDG_CONFIG_HOME", &machine.path("xdg"));
        let own = machine.path("xdg/glm-acp-agent/credentials.json");
        assert_eq!(locator(&machine), own);
        for name in ["GLM_API_KEY", "ZAI_API_KEY", "Z_AI_API_KEY"] {
            machine.set(name, "env-key");
            assert_eq!(locator(&machine), name);
        }
        assert_eq!(machine.session(Zai, "opencode", "zhipuai/glm-6").len(), 1);
        assert!(machine.session(Zai, "opencode", "openai/gpt-6").is_empty());
    }

    #[test]
    fn the_plan_is_shown_with_its_details() {
        let mut machine = Machine::new();
        machine.set("ZAI_API_KEY", "key").answers(
            200,
            json!({"data": [{"productName": "GLM Coding Pro", "status": "VALID",
                "purchaseTime": "2026-12-01 10:00:00", "valid": true}]}),
        );
        let expected = json!({
            "status": "available",
            "planLabel": "GLM Coding Pro",
            "windows": [],
            "balances": [],
            "details": [
                {"id": "status", "label": "Status", "value": "VALID"},
                {"id": "valid", "label": "Valid", "value": "true"},
                {"id": "purchase_time", "label": "Purchased", "value": "2026-12-01 10:00:00"},
            ],
        });
        assert_eq!(machine.usage(Zai), Ok(expected));
        for (body, problem) in [
            (
                json!({"data": []}),
                json!({"kind": "no_quota", "detail": "No active coding plan"}),
            ),
            (
                json!({"success": false, "code": 401, "msg": "bad key"}),
                json!({"kind": "rejected", "status": 401}),
            ),
        ] {
            machine.answers(200, body);
            let report = machine.usage(Zai).unwrap();
            assert_eq!(report, json!({"status": "unavailable", "problem": problem}));
        }
    }
}
