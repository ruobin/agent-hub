//! The toolkit's icons, and the agents' logos.

use agent_hub::model::Provider;
use gpui_kit::{AssetSource, SharedString};
use std::borrow::Cow;

pub struct Icons;

pub fn logo(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "logos/claude.svg",
        Provider::Codex => "logos/codex.svg",
        Provider::Antigravity => "logos/antigravity.svg",
    }
}

impl AssetSource for Icons {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        let file: &[u8] = match path {
            "logos/claude.svg" => include_bytes!("../icons/claude.svg"),
            "logos/codex.svg" => include_bytes!("../icons/codex.svg"),
            "logos/antigravity.svg" => include_bytes!("../icons/antigravity.svg"),
            _ => return gpui_kit::assets::Assets.load(path),
        };
        Ok(Some(Cow::Borrowed(file)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}
