//! Same workspace API as the browser. A native owner must name both the
//! running loopback listener and its home, even from a source checkout.
use anyhow::{Context, Result, bail, ensure};
use eventsource_stream::Eventsource;
use futures_util::StreamExt;
use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;

pub struct Api {
    client: Client,
    base: Url,
}

#[cfg(not(target_family = "wasm"))]
impl Api {
    pub fn local(env: &impl spark_common::paths::Environment) -> Result<Self> {
        use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
        use std::net::SocketAddr;

        // Mirror spark-cli's refusal to borrow owner authority in agent sessions.
        for key in [
            "SPARK_API_TOKEN",
            "SPARK_AGENT_API_TOKEN",
            "SPARK_AGENT_API_ORIGIN",
            "SPARK_AGENT_LOOPBACK_URL",
            "SPARK_CONVERSATION_HANDLE",
            "SPARK_RUN_ID",
        ] {
            ensure!(
                !env.is_set(key),
                "Start Spark GPUI from an owner shell without {key}"
            );
        }
        let origin = env
            .get_var("SPARK_API_BASE_URL")
            .context("Set SPARK_API_BASE_URL")?;
        let addr: SocketAddr = origin
            .strip_prefix("http://")
            .and_then(|s| s.parse().ok())
            .filter(|addr: &SocketAddr| addr.ip().is_loopback())
            .context("Use a loopback address such as http://127.0.0.1:8000")?;
        ensure!(
            env.get_var("SPARK_HOME").is_some_and(|s| !s.is_empty()),
            "Set SPARK_HOME to the server's data directory"
        );
        let home = spark_common::settings::resolve_data_dir(env)?;
        let token = std::fs::read_to_string(home.join("runtime/owner.token"))
            .context("Could not read SPARK_HOME/runtime/owner.token. Is the server running?")?;
        let mut bearer = HeaderValue::from_str(&format!("Bearer {}", token.trim()))?;
        bearer.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, bearer);
        Ok(Self {
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .default_headers(headers)
                .build()?,
            base: Url::parse(&format!("http://{addr}/workspace/api/"))?,
        })
    }
}

impl Api {
    #[cfg(target_family = "wasm")]
    pub fn browser() -> Self {
        let origin = web_sys::window().unwrap().location().origin().unwrap();
        Self {
            client: Client::new(),
            base: Url::parse(&format!("{origin}/workspace/api/")).unwrap(),
        }
    }

    pub fn live(&self, active: Option<(&str, &str)>) -> RequestBuilder {
        let mut request = self
            .client
            .get(self.base.join("live/events").unwrap())
            .query(&[("include_conversations", "true")]);
        if let Some((id, project)) = active {
            request = request.query(&[
                ("conversation_id", id),
                ("conversation_project_path", project),
            ]);
        }
        request
    }

    fn conversation(&self, id: &str) -> Url {
        let mut url = self.base.join("conversations").unwrap();
        url.path_segments_mut().unwrap().push(id);
        url
    }

    pub fn older(&self, id: &str, project: &str, before: &str) -> RequestBuilder {
        self.client
            .get(self.conversation(id))
            .query(&[("project_path", project), ("before", before)])
    }

    pub fn send(&self, id: &str, project: &str, message: &str, turn: &str) -> RequestBuilder {
        let mut url = self.conversation(id);
        url.path_segments_mut().unwrap().push("turns");
        self.client.post(url).json(&serde_json::json!({
            "project_path": project, "message": message, "client_turn_id": turn
        }))
    }
}

pub async fn json(request: RequestBuilder) -> Result<Value> {
    let response = request
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    let status = response.status();
    let data: Value = response
        .json()
        .await
        .with_context(|| format!("{status} — invalid JSON response"))?;
    ensure!(
        status.is_success(),
        "{status} {}",
        data["detail"].as_str().unwrap_or("Request failed")
    );
    Ok(data)
}

pub async fn listen(
    request: RequestBuilder,
    mut apply: impl FnMut(Value) -> Result<()>,
) -> Result<()> {
    let response = request.send().await?.error_for_status()?;
    let mut events = response.bytes_stream().eventsource();
    while let Some(event) = events.next().await {
        apply(serde_json::from_str(&event?.data)?)?;
    }
    bail!("Live connection closed")
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;

    #[test]
    fn owner_token_is_never_looked_up_for_remote_or_managed_clients() {
        for url in [
            "https://example.org",
            "http://127.0.0.1:8000@remote.test",
            "http://192.0.2.1:8000",
        ] {
            let env = [("SPARK_API_BASE_URL".into(), url.into())];
            assert!(
                Api::local(&env)
                    .err()
                    .unwrap()
                    .to_string()
                    .contains("loopback")
            );
        }
        let env = [("SPARK_CONVERSATION_HANDLE".into(), "test".into())];
        assert!(
            Api::local(&env)
                .err()
                .unwrap()
                .to_string()
                .contains("owner shell")
        );
    }
}
