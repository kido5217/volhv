use crate::settings::Settings;
use clap::Subcommand;

#[derive(Subcommand)]
pub enum SettingsCommand {
    /// Print resolved settings (the API key is never shown).
    Show,
}

pub fn run(command: SettingsCommand, settings: &Settings) {
    match command {
        SettingsCommand::Show => print!("{}", render(settings)),
    }
}

/// The spec's display surface: values except the key, which is reported
/// only as present/absent.
fn render(settings: &Settings) -> String {
    let key = match &settings.llm.key {
        Some(_) => "present (redacted)",
        None => "absent",
    };
    format!(
        "llm.url = {}\nllm.model_id = {}\nllm.key = {key}\n",
        settings.llm.url, settings.llm.model_id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{LlmSettings, Secret};

    fn settings_with_key(key: &str) -> Settings {
        Settings {
            llm: LlmSettings {
                url: "https://ai.kido.ws/v1".into(),
                model_id: "Qwen3.8-Flash-Next".into(),
                key: Some(Secret::new(key.into())),
            },
        }
    }

    #[test]
    fn show_reports_presence_without_the_value() {
        let out = render(&settings_with_key("sk-SENTINEL-shown-9f3"));
        assert!(out.contains("https://ai.kido.ws/v1"));
        assert!(out.contains("Qwen3.8-Flash-Next"));
        assert!(out.contains("present (redacted)"));
        assert!(!out.contains("sk-SENTINEL-shown-9f3"));
    }

    #[test]
    fn resolved_key_never_reaches_display_surfaces() {
        // End-to-end: sentinel enters through the file, must be absent
        // from both Debug of resolved Settings and the `show` render
        // (tasks 4.2; review F5).
        let dir = std::env::temp_dir().join(format!("volhv-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("volhv.toml"),
            "[llm]\nkey = \"SENTINEL-E2E-7c1\"\n",
        )
        .unwrap();
        let settings =
            crate::settings::resolve_at(&dir, crate::settings::FileSelection::Default).unwrap();
        assert!(settings.llm.key.is_some());
        assert!(!format!("{settings:?}").contains("SENTINEL-E2E-7c1"));
        assert!(!render(&settings).contains("SENTINEL-E2E-7c1"));
    }

    #[test]
    fn show_marks_absent_key() {
        let s = Settings {
            llm: LlmSettings {
                url: "https://x.test".into(),
                model_id: "m".into(),
                key: None,
            },
        };
        assert!(render(&s).contains("absent"));
    }
}
