//! Which Spark server a command calls, and where that target came from.

use clap::ArgMatches;
use spark_common::paths::Environment;
use spark_common::source_checkout::{require_explicit_agent_base_url_with_env, source_guard_root};
use spark_common::SparkCommonError;

use crate::input::value_of;
use crate::output::{json_error, CommandOutput};
use crate::{ApiRequestPlan, EXIT_GENERAL_FAILURE};

/// `--base-url`, then `SPARK_API_BASE_URL`, then
/// the saved target, then the default; a source checkout refuses the default.
pub(crate) fn with_target(
    plan: ApiRequestPlan,
    names: &[&str],
    m: &ArgMatches,
    env: &impl Environment,
) -> Result<ApiRequestPlan, CommandOutput> {
    let flag = value_of(m, "base-url");
    let command = format!("spark {}", names.join(" "));
    match require_explicit_agent_base_url_with_env(
        &command,
        flag.as_deref(),
        &source_guard_root("spark"),
        env,
    ) {
        Ok(()) => {}
        Err(SparkCommonError::SourceCheckoutGuard(message)) => {
            return Err(json_error(message, EXIT_GENERAL_FAILURE))
        }
        Err(error) => return Err(json_error(error.to_string(), EXIT_GENERAL_FAILURE)),
    }
    let env_url = env
        .get_var("SPARK_API_BASE_URL")
        .map(|url| url.trim().to_string())
        .filter(|url| !url.is_empty());
    let (base_url, target_source) = match (flag, env_url) {
        (Some(url), _) => (url, "flag"),
        (None, Some(url)) => (url, "env"),
        (None, None) => {
            let fail = |error: String| json_error(error, EXIT_GENERAL_FAILURE);
            let bootstrap =
                spark_common::settings::resolve_settings_with_env(&Default::default(), env)
                    .map_err(|error| fail(error.to_string()))?;
            let (url, label) =
                spark_storage::settings::resolve_client_api_base_url(&bootstrap.config_dir, env)
                    .map_err(|error| fail(error.to_string()))?;
            (
                url,
                if label == "stored" {
                    "saved"
                } else {
                    "default"
                },
            )
        }
    };
    Ok(ApiRequestPlan {
        base_url,
        target_source,
        ..plan
    })
}

/// `value` as an http(s) URL naming only an origin: the root path, and no
/// query, fragment or user information.
pub(crate) fn origin_url(value: &str) -> Option<reqwest::Url> {
    let url = reqwest::Url::parse(value).ok()?;
    let origin_only = matches!(url.scheme(), "http" | "https")
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none();
    origin_only.then_some(url)
}
