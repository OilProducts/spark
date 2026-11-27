#[path = "contracts/agent_settings_launch_contracts.rs"]
mod agent_settings_launch_contracts;
#[path = "contracts/execution_lock_contracts.rs"]
mod execution_lock_contracts;
#[path = "contracts/execution_placement_contracts.rs"]
mod execution_placement_contracts;
#[path = "contracts/flow_crud_contracts.rs"]
mod flow_crud_contracts;
#[path = "contracts/flow_directory_contracts.rs"]
mod flow_directory_contracts;
#[path = "../../test-fixtures/isolated_spark_env.rs"]
mod isolated_spark_env;
#[path = "contracts/llm_profiles_contracts.rs"]
mod llm_profiles_contracts;
#[path = "contracts/pipeline_control_contracts.rs"]
mod pipeline_control_contracts;
#[path = "contracts/pipeline_inspection_contracts.rs"]
mod pipeline_inspection_contracts;
#[path = "contracts/pipeline_lifecycle_contracts.rs"]
mod pipeline_lifecycle_contracts;
#[path = "contracts/pipeline_steer_contracts.rs"]
mod pipeline_steer_contracts;
#[path = "contracts/preview_route_contracts.rs"]
mod preview_route_contracts;
#[path = "contracts/required_model_contracts.rs"]
mod required_model_contracts;
#[path = "contracts/run_recovery_contracts.rs"]
mod run_recovery_contracts;
#[path = "contracts/status_route_contracts.rs"]
mod status_route_contracts;
#[path = "contracts/validation_loop_contracts.rs"]
mod validation_loop_contracts;
#[path = "contracts/worktree_lifecycle_contracts.rs"]
mod worktree_lifecycle_contracts;

#[path = "contracts/fake_compatible_server.rs"]
#[allow(dead_code)]
mod fake_compatible_server;
#[path = "contracts/flow_install.rs"]
mod flow_install;
#[allow(unused_imports)]
pub(crate) use flow_install::{install_flow, install_org_flow};
