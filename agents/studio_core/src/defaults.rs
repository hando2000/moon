//! The configuration, prompts and skills that ship with Moon (ADR-37).

/// Part of the instructions of every agent run. The person cannot edit it.
pub fn worker_prompt() -> &'static str {
    include_str!("../assets/prompts/worker.md")
}

/// Main Agent's system prompt. The person cannot edit it.
pub fn main_agent_prompt() -> &'static str {
    include_str!("../assets/prompts/main_agent.md")
}

#[cfg(test)]
mod tests {
    use crate::config::Setup;

    #[test]
    fn default_configuration_has_the_shape_of_setup() {
        serde_json::from_str::<Setup>(include_str!("../assets/defaults.json")).unwrap();
    }
}
