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
/// only as present/absent. Project roots are operator-declared anchors,
/// not secrets (sessions spec: the `volhv settings` surface shows them).
fn render(settings: &Settings) -> String {
    let key = match &settings.llm.key {
        Some(_) => "present (redacted)",
        None => "absent",
    };
    let roots = if settings.projects.roots.is_empty() {
        String::from("(none)")
    } else {
        settings
            .projects
            .roots
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "llm.url = {}\nllm.model_id = {}\nllm.key = {key}\nprojects.roots = {roots}\n",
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
            log: crate::settings::LogSettings::default(),
            database: crate::settings::DatabaseSettings {
                url: "sqlite:///test/dev.db".into(),
            },
            server: crate::settings::ServerSettings {
                listen: crate::settings::DEFAULT_LISTEN.into(),
            },
            projects: crate::settings::ProjectsSettings { roots: vec![] },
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
            log: crate::settings::LogSettings::default(),
            database: crate::settings::DatabaseSettings {
                url: "sqlite:///test/dev.db".into(),
            },
            server: crate::settings::ServerSettings {
                listen: crate::settings::DEFAULT_LISTEN.into(),
            },
            projects: crate::settings::ProjectsSettings { roots: vec![] },
        };
        assert!(render(&s).contains("absent"));
    }

    /// Golden of the pre-server-logging display surface: `settings show`
    /// must stay byte-identical with and without a `[log]` section —
    /// the change adds no display surface (spec: settings resolution
    /// unchanged; tasks 2.4).
    const GOLDEN_SHOW: &str = "llm.url = https://ai.kido.ws/v1\n\
                               llm.model_id = Qwen3.8-Flash-Next\n\
                               llm.key = absent\n\
                               projects.roots = (none)\n";

    #[test]
    fn golden_output_unchanged_with_and_without_log_section() {
        let dir = std::env::temp_dir().join(format!("volhv-golden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let s = crate::settings::resolve_at(&dir, crate::settings::FileSelection::Default).unwrap();
        assert_eq!(render(&s), GOLDEN_SHOW, "defaults-only drift");

        std::fs::write(
            dir.join("volhv.toml"),
            "[log]\ndirective = \"debug\"\nkeep = 3\npath = \"logs\"\n",
        )
        .unwrap();
        let s = crate::settings::resolve_at(&dir, crate::settings::FileSelection::Default).unwrap();
        assert_eq!(render(&s), GOLDEN_SHOW, "[log] must not surface in show");

        // server-block-store 2.6: same rule for the new [database] section.
        std::fs::write(
            dir.join("volhv.toml"),
            "[log]\ndirective = \"debug\"\nkeep = 3\npath = \"logs\"\n[database]\nurl = \"sqlite://./golden.db\"\n",
        )
        .unwrap();
        let s = crate::settings::resolve_at(&dir, crate::settings::FileSelection::Default).unwrap();
        assert_eq!(
            render(&s),
            GOLDEN_SHOW,
            "[database] must not surface in show"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declared_project_roots_surface_in_show() {
        // Sessions spec scenario "Declared roots resolve as given": the
        // `volhv settings` surface displays them.
        let dir = std::env::temp_dir().join(format!("volhv-roots-show-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("volhv.toml"),
            "[projects]\nroots = [\"/srv/work\"]\n",
        )
        .unwrap();
        let s = crate::settings::resolve_at(&dir, crate::settings::FileSelection::Default).unwrap();
        let out = render(&s);
        assert!(out.contains("projects.roots = /srv/work"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
