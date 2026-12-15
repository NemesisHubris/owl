//! `privacy__reveal`: the model asks to see one value the privacy guard masked (Owl
//! addition). The engine handles the call itself; the guard decides
//! ([`lumo_llm::Provider::privacy_reveal`]). Offered only while the guard is on.

use lumo_llm::ToolSpec;
use serde_json::json;

pub use lumo_llm::privacy::REVEAL_TOOL as NAME;

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: NAME.into(),
        description: "Personal data is hidden from you behind placeholders such as \
            <EMAIL_ADDRESS_1>. Tools you call get the real value when you write the placeholder, \
            so you rarely need to see it. Only when you must read a value yourself (to check its \
            format, say), ask with this: one placeholder and the reason. You see it once, and the \
            request is logged. Keys, passwords and words the user listed are never shown."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "placeholder": {"type": "string", "description": "The placeholder's name without the angle brackets, e.g. EMAIL_ADDRESS_1."},
                "reason": {"type": "string", "description": "Why you need to see it, in a few words."}
            },
            "required": ["placeholder", "reason"]
        }),
    }
}
