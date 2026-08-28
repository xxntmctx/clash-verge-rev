use anyhow::Result;
use percent_encoding::percent_decode_str;
use smartstring::alias::String;
use tauri::Url;

use crate::{
    config::{Config, PrfItem, profiles},
    core::{CoreManager, handle, timer::Timer},
    utils::help,
};
use clash_verge_logging::{Type, logging, logging_error};

pub(super) async fn resolve_scheme(param: &str) -> Result<()> {
    let param_str = if param.starts_with("[") && param.len() > 4 {
        param
            .get(2..param.len() - 2)
            .ok_or_else(|| anyhow::anyhow!("Invalid string slice boundaries"))?
    } else {
        param
    };
    let masked_deep_link = help::mask_url(param_str);

    logging!(debug, Type::Config, "received deep link: {masked_deep_link}");

    let link_parsed = Url::parse(param_str)
        .map_err(|e| anyhow::anyhow!("failed to parse deep link: {e:?}, param: {masked_deep_link}"))?;

    let Some((url, name)) = extract_subscription_info(&link_parsed) else {
        logging!(
            warn,
            Type::Config,
            "missing url parameter in deep link: {masked_deep_link}"
        );
        return Ok(());
    };

    import_subscription(&url, name.as_ref()).await;
    Ok(())
}

// Modified: robustly extract subscription url and name from query_pairs
fn extract_subscription_info(link_parsed: &Url) -> Option<(std::string::String, Option<String>)> {
    if !matches!(link_parsed.scheme(), "clash" | "clash-verge") {
        return None;
    }

    let mut name = None;
    let mut url = None;

    for (key, value) in link_parsed.query_pairs() {
        match key.as_ref() {
            "name" => {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    name = Some(trimmed.into());
                }
            }
            "url" => {
                let decoded = decode_subscription_url(&value);
                if !decoded.trim().is_empty() {
                    url = Some(decoded);
                }
            }
            _ => {}
        }
    }

    url.map(|u| (u, name))
}

fn decode_subscription_url(raw_url: &str) -> std::string::String {
    // Avoid double-decoding nested subscription URLs; decode only when needed.
    if Url::parse(raw_url).is_ok() {
        return raw_url.to_string();
    }

    let mut candidate = raw_url.to_string();
    for _ in 0..2 {
        let next = percent_decode_str(&candidate).decode_utf8_lossy().to_string();
        if next == candidate {
            break;
        }
        candidate = next;
        if Url::parse(&candidate).is_ok() {
            break;
        }
    }
    candidate
}

async fn import_subscription(url: &str, name: Option<&String>) {
    let had_current_profile = {
        let profiles = Config::profiles().await;
        profiles.latest_arc().current.is_some()
    };

    let Some(mut item) = fetch_profile_item(url, name).await else {
        return;
    };

    let uid = item.uid.clone().unwrap_or_default();
    if let Err(e) = profiles::profiles_append_item_safe(&mut item).await {
        logging!(error, Type::Config, "failed to import subscription url: {:?}", e);
        Config::profiles().await.discard();
        handle::Handle::notice_message("import_sub_url::error", e.to_string());
        return;
    }

    if let Err(e) = profiles::profiles_save_file_safe().await {
        logging!(error, Type::Config, "failed to save imported subscription: {}", e);
        handle::Handle::notice_message("import_sub_url::error", e.to_string());
        return;
    }
    logging_error!(Type::Timer, Timer::global().refresh().await);
    handle::Handle::notice_message(
        "import_sub_url::ok",
        "", // 空 msg 传入，我们不希望导致 后端-前端-后端 死循环，这里只做提醒。
    );

    post_import_updates(&uid, had_current_profile).await;
}

async fn fetch_profile_item(url: &str, name: Option<&String>) -> Option<PrfItem> {
    match PrfItem::from_url(url, name, None, None).await {
        Ok(item) => Some(item),
        Err(e) => {
            logging!(error, Type::Config, "failed to parse profile from url: {:?}", e);
            handle::Handle::notice_message("import_sub_url::error", e.to_string());
            None
        }
    }
}

async fn post_import_updates(uid: &String, had_current_profile: bool) {
    handle::Handle::refresh_verge();
    handle::Handle::notify_profile_changed(uid);

    let should_update_core = if uid.is_empty() || had_current_profile {
        false
    } else {
        let profiles = Config::profiles().await;
        profiles.latest_arc().current.as_ref() == Some(uid)
    };

    if should_update_core {
        refresh_core_config().await;
    }
}

async fn refresh_core_config() {
    logging!(
        info,
        Type::Config,
        "Deep link import set current profile; refreshing core config"
    );
    match CoreManager::global().update_config_forced().await {
        Ok(outcome) if outcome.is_valid() => handle::Handle::refresh_clash(),
        Ok(outcome) => {
            let message = outcome.to_string();
            logging!(warn, Type::Config, "Apply config failed: {}", message);
            handle::Handle::notice_message("config_validate::error", message);
        }
        Err(err) => {
            logging!(error, Type::Config, "Apply config error: {}", err);
            handle::Handle::notice_message("update_failed", format!("{err}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_subscription_info_url_first() {
        let raw = "clash://install-config?url=https%3A%2F%2Fdydoc.yuncatdy.top%2Fnews%2Fsearch%2Fheadlines%2Ftechnology-updates%2Fapi%2Fa885cb55d452158079b38be6e8bfd95b&name=cloud.yuncat.net";
        let parsed = Url::parse(raw).unwrap();
        let (url, name) = extract_subscription_info(&parsed).unwrap();
        assert_eq!(url, "https://dydoc.yuncatdy.top/news/search/headlines/technology-updates/api/a885cb55d452158079b38be6e8bfd95b");
        assert_eq!(name.as_deref(), Some("cloud.yuncat.net"));
    }

    #[test]
    fn test_extract_subscription_info_chinese_name() {
        let raw = "clash://install-config?url=https%3A%2F%2Fdydoc.yuncatdy.top%2Fnews%2Fsearch%2Fheadlines%2Ftechnology-updates%2Fapi%2Fa885cb55d452158079b38be6e8bfd95b&name=%E5%AE%98%E7%BD%91";
        let parsed = Url::parse(raw).unwrap();
        let (url, name) = extract_subscription_info(&parsed).unwrap();
        assert_eq!(url, "https://dydoc.yuncatdy.top/news/search/headlines/technology-updates/api/a885cb55d452158079b38be6e8bfd95b");
        assert_eq!(name.as_deref(), Some("官网"));
    }

    #[test]
    fn test_extract_subscription_info_name_first() {
        let raw = "clash-verge://install-config?name=官网&url=https%3A%2F%2Fexample.com%2Fsub";
        let parsed = Url::parse(raw).unwrap();
        let (url, name) = extract_subscription_info(&parsed).unwrap();
        assert_eq!(url, "https://example.com/sub");
        assert_eq!(name.as_deref(), Some("官网"));
    }

    #[test]
    fn test_extract_subscription_info_no_name() {
        let raw = "clash://install-config?url=https%3A%2F%2Fexample.com%2Fsub";
        let parsed = Url::parse(raw).unwrap();
        let (url, name) = extract_subscription_info(&parsed).unwrap();
        assert_eq!(url, "https://example.com/sub");
        assert_eq!(name, None);
    }
}
