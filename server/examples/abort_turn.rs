//! Manual-check harness (web/README checklist step 3): a server whose
//! scripted provider dies mid-turn, so the code-3 failed-state path can
//! be walked in a real browser. `cargo run -p server --example abort_turn`
//! then open http://127.0.0.1:8765/ (build the client first, or `pnpm dev`).

use server::app::AppState;
use server::provider::ScriptedProvider;
use server::settings::{
    DEFAULT_LISTEN, DatabaseSettings, LlmSettings, LogSettings, ProjectsSettings, ServerSettings,
    Settings,
};
use server::store::BlockStore;
use std::sync::Arc;
use std::time::Duration;

#[tokio::main]
async fn main() {
    let dir = std::env::temp_dir().join("volhv-abort-demo");
    std::fs::create_dir_all(&dir).unwrap();
    let settings = Settings {
        llm: LlmSettings {
            url: "https://x.test".into(),
            model_id: "demo".into(),
            key: None,
        },
        log: LogSettings::default(),
        database: DatabaseSettings {
            url: format!("sqlite://{}/abort.db", dir.display()),
        },
        server: ServerSettings {
            listen: DEFAULT_LISTEN.into(),
        },
        projects: ProjectsSettings { roots: vec![] },
    };
    let store = Arc::new(BlockStore::open(&settings).await.unwrap());
    let provider = Arc::new(
        ScriptedProvider::new("this answer will die half way through on purpose")
            .chunk_size(6)
            .delay(Duration::from_millis(150))
            .abort_at(6),
    );
    let state = Arc::new(AppState::open(store, provider).await.unwrap());
    let listen = settings.server.listen.clone();
    println!("abort-turn demo on http://{listen} (Ctrl-C to stop)");
    let listener = tokio::net::TcpListener::bind(&*listen).await.unwrap();
    axum::serve(listener, state.router_with_web(Some("web/dist".into())))
        .await
        .unwrap();
}
