//! [`AttractorApiService`]: the route handlers over a Spark installation's
//! run store and flows. Each submodule holds one domain's handlers.

use std::path::Path;
use std::sync::Arc;

use attractor_dsl::FlowRoots;
use attractor_runtime::{RunStore, RuntimeHandlerRunner};
use serde_json::json;
use spark_common::settings::SparkSettings;

use crate::router::dispatch_attractor_route;
use crate::runtime_control::execution_placement_settings;
use crate::types::RuntimeRouteResponse;

mod artifacts;
mod control;
mod execution;
mod flows;
mod inspection;
mod launch;
mod questions;
mod recovery;
mod runs;
mod steer;

pub type RuntimeHandlerRunnerFactory = Arc<dyn Fn() -> RuntimeHandlerRunner + Send + Sync>;
pub type ContainerCommandRunnerFactory =
    Arc<dyn Fn() -> Box<dyn attractor_execution::ContainerCommandRunner> + Send + Sync>;

#[derive(Clone)]
pub struct AttractorApiService {
    settings: SparkSettings,
    runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    container_command_runner_factory: Option<ContainerCommandRunnerFactory>,
    run_event_observer: Option<attractor_runtime::RunEventObserver>,
}

impl AttractorApiService {
    pub fn new(settings: SparkSettings) -> Self {
        Self::new_with_runtime_handler_runner_factory(
            settings,
            default_runtime_handler_runner_factory(),
        )
    }

    pub fn new_with_runtime_handler_runner_factory(
        settings: SparkSettings,
        runtime_handler_runner_factory: RuntimeHandlerRunnerFactory,
    ) -> Self {
        Self {
            settings,
            runtime_handler_runner_factory,
            container_command_runner_factory: None,
            run_event_observer: None,
        }
    }

    pub fn with_container_command_runner_factory(
        mut self,
        factory: ContainerCommandRunnerFactory,
    ) -> Self {
        self.container_command_runner_factory = Some(factory);
        self
    }

    pub fn with_run_event_observer(
        mut self,
        observer: attractor_runtime::RunEventObserver,
    ) -> Self {
        self.run_event_observer = Some(observer);
        self
    }

    fn observed_store(&self) -> RunStore {
        let store = RunStore::for_settings(&self.settings);
        match &self.run_event_observer {
            Some(observer) => store.with_run_event_observer(observer.clone()),
            None => store,
        }
    }

    fn observed_node_executor(
        &self,
        selection: attractor_execution::ExecutionProfileSelection,
    ) -> attractor_execution::ContainerizedNodeExecutor {
        let runner = (self.runtime_handler_runner_factory.as_ref())();
        let runner = match &self.run_event_observer {
            Some(observer) => runner.with_run_event_observer(observer.clone()),
            None => runner,
        };
        let executor = attractor_execution::ContainerizedNodeExecutor::new(selection, runner)
            .keep_container_open();
        match &self.container_command_runner_factory {
            Some(factory) => executor.with_boxed_command_runner(factory()),
            None => executor,
        }
    }

    pub fn get_status(&self) -> RuntimeRouteResponse {
        RuntimeRouteResponse::json(
            200,
            json!({
                "status": "idle",
                "outcome": null,
                "outcome_reason_code": null,
                "outcome_reason_message": null,
                "last_error": "",
                "last_working_directory": "",
                "last_model": "",
                "last_completed_nodes": [],
                "last_flow_name": "",
            }),
        )
    }

    /// The roots flows resolve through for `project_path`: its definitions,
    /// then the bundled library; none means bundled only.
    pub fn flow_roots(&self, project_path: Option<&str>) -> FlowRoots {
        flow_roots(&self.settings, project_path)
    }

    pub fn list_llm_profiles(&self) -> RuntimeRouteResponse {
        let path = self.settings.config_dir.join("spark.toml");
        let document = match spark_storage::settings::read_settings_document(&path) {
            Ok(document) => document,
            Err(error) => {
                return RuntimeRouteResponse::json(400, json!({"detail": error.to_string()}))
            }
        };
        match unified_llm_adapter::profiles::parse_llm_profiles(&document.values) {
            Ok(profiles) => RuntimeRouteResponse::json(
                200,
                json!({"profiles": profiles.values().map(|profile| profile.to_public_value(&unified_llm_adapter::profiles::ProcessLlmProfileEnvironment)).collect::<Vec<_>>(), "revision": document.revision}),
            ),
            Err(error) => RuntimeRouteResponse::json(400, json!({"detail": error.to_string()})),
        }
    }

    pub fn get_execution_placement_settings(&self) -> RuntimeRouteResponse {
        execution_placement_settings(&self.settings)
    }

    /// Dispatches an in-process request, whose body is JSON.
    pub fn dispatch(&self, method: &str, path: &str, body: &str) -> RuntimeRouteResponse {
        dispatch_attractor_route(self, method, path, body, true)
    }
}

pub fn default_runtime_handler_runner_factory() -> RuntimeHandlerRunnerFactory {
    Arc::new(RuntimeHandlerRunner::new)
}

pub fn rust_llm_runtime_handler_runner_factory(
    client: unified_llm_adapter::Client,
) -> RuntimeHandlerRunnerFactory {
    Arc::new(move || {
        RuntimeHandlerRunner::new()
            .with_rust_llm_client(client.clone())
            // Real deployments block human gates until answered; the default
            // factory (tests) keeps skip semantics.
            .with_blocking_human_gates()
    })
}

/// The roots flows resolve through for `project_path` (none: bundled only).
pub fn flow_roots(settings: &SparkSettings, project_path: Option<&str>) -> FlowRoots {
    let project = project_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(Path::new);
    FlowRoots::new(settings.bundled_dir(), project)
}

/// The project a run's flows resolve through. `record.project_path` is always
/// set (it keys the run's storage), so only a run that started with an org
/// root resolves through it; others stay bundled only.
fn run_flow_project(bundle: &attractor_runtime::RunMeta) -> Option<String> {
    let record = bundle.record.as_ref()?;
    match &bundle.checkpoint {
        Some(checkpoint) if !checkpoint.context.contains_key("internal.org_root") => None,
        _ => Some(record.project_path.clone()),
    }
}
