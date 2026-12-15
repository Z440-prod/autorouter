/// A signed-in catalog with every preferred model, shared by the library and executable tests.
fn catalog() -> Catalog {
    let efforts: Vec<_> = ["low", "medium", "high", "xhigh", "max", "ultra"]
        .map(|effort| serde_json::json!({"reasoningEffort": effort}))
        .into();
    let models: Vec<_> = [
        "gpt-6.3-astra",
        "gpt-6.2-sol",
        "gpt-6.1-terra",
        "gpt-6-luna",
    ]
    .map(|id| {
        serde_json::json!({"model": id, "displayName": id,
                "supportedReasoningEfforts": efforts})
    })
    .into();
    serde_json::from_value(serde_json::json!({"provider": "openai",
        "authentication": "chatgpt", "models": models,
        "catalogOverride": false, "fetchedAt": 0}))
    .unwrap()
}
