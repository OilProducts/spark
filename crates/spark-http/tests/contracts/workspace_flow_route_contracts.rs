use std::path::Path;

use crate::build_app;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use spark_common::settings::SparkSettings;
use tower::ServiceExt;

#[tokio::test]
async fn workspace_flow_list_detail_files_and_validate_routes_layer_the_project_org() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(
        &settings,
        "ops/review/inspectable",
        json!({
            "schema_version": "2",
            "id": "inspectable",
            "title": "Inspectable Graph",
            "goal": "Inspect graph behavior",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {
                            "to": "human_review",
                            "description": "Enter the first workflow step."
                        }
                    }
                },
                "human_review": {
                    "kind": "human_gate",
                    "label": "Human Review",
                    "config": {"kind": "human_gate", "prompt": "Review the result"},
                    "routes": {
                        "done": {
                            "to": "done",
                            "label": "done",
                            "description": "The reviewer chose done."
                        }
                    }
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"}
                    }
                }
            }
        }),
    );
    let inspectable = settings.bundled_dir().join("flows/ops/review/inspectable");
    // Files are served as written, not re-serialized.
    let flow_md = inspectable.join("flow.md");
    let authored = format!(
        "{}\n\n",
        std::fs::read_to_string(&flow_md).expect("flow.md")
    );
    std::fs::write(&flow_md, &authored).expect("hand-edited flow.md");
    write_flow(&settings, "shared", simple_flow("shared", "shared"));
    // The project's copy of `shared` replaces the bundled one, with a lock.
    let project = temp.path().join("project");
    let org_flows = spark_common::project::definitions_dir(&project).join("flows");
    let mut project_shared = simple_flow("shared", "Project Shared");
    project_shared["execution_lock"] = json!({"scope": "project", "key": "integration"});
    write_flow_at(&org_flows.join("shared"), project_shared);
    // A project flow whose node names a role that does not exist.
    write_flow_at(
        &org_flows.join("roleless"),
        json!({
            "schema_version": "2",
            "id": "roleless",
            "nodes": {
                "start": {
                    "kind": "start",
                    "config": {"kind": "start"},
                    "routes": {
                        "next": {
                            "to": "review",
                            "description": "Enter the first workflow step."
                        }
                    }
                },
                "review": {
                    "kind": "agent_task",
                    "role": "nobody",
                    "config": {"kind": "agent_task", "prompt": "Review."},
                    "contracts": {"response": "decision_envelope"},
                    "routes": {"done": {"to": "done", "description": "The step is complete."}}
                },
                "done": {
                    "kind": "exit",
                    "config": {
                        "kind": "exit",
                        "result": {"name": "completed", "outcome": "success"}
                    }
                }
            }
        }),
    );
    let app = build_app(settings.clone()).expect("app");
    let query = format!("?project_path={}", project.display());

    let bundled = request_json(app.clone(), "GET", "/workspace/api/flows", None).await;
    assert_eq!(bundled.0, StatusCode::OK);
    assert_eq!(bundled.1.as_array().expect("flows").len(), 2);
    assert_eq!(bundled.1[1]["title"], "shared");
    assert_eq!(bundled.1[1]["execution_lock"], Value::Null);

    let layered = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/flows{query}"),
        None,
    )
    .await;
    assert_eq!(layered.0, StatusCode::OK);
    let names: Vec<_> = layered
        .1
        .as_array()
        .expect("flows")
        .iter()
        .map(|flow| flow["name"].clone())
        .collect();
    assert_eq!(
        names,
        [
            json!("ops/review/inspectable"),
            json!("roleless"),
            json!("shared")
        ]
    );
    assert_eq!(layered.1[2]["title"], "Project Shared");
    assert_eq!(
        layered.1[2]["execution_lock"],
        json!({"scope": "project", "key": "integration", "conflict_policy": "queue"})
    );
    assert!(layered.1[2].get("effective_launch_policy").is_none());

    let detail = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/flows/ops/review/inspectable{query}"),
        None,
    )
    .await;
    assert_eq!(detail.0, StatusCode::OK);
    assert_eq!(detail.1["title"], "Inspectable Graph");
    assert_eq!(detail.1["features"]["has_human_gate"], true);

    let files = request_json(
        app.clone(),
        "GET",
        "/workspace/api/flows/ops/review/inspectable/files",
        None,
    )
    .await;
    assert_eq!(files.0, StatusCode::OK, "{}", files.1);
    assert!(files.2.starts_with("application/json"), "{}", files.2);
    let read = |dir: &Path, name: &str| json!({"name": name, "content": std::fs::read_to_string(dir.join(name)).expect(name)});
    assert_eq!(
        files.1,
        json!({
            "name": "ops/review/inspectable",
            "layer": "bundled",
            "path": spark_common::paths::canonicalize_clean(&inspectable).expect("canonical").to_string_lossy(),
            "files": [
                {"name": "flow.md", "content": authored},
                read(&inspectable, "done.md"),
                read(&inspectable, "human_review.md"),
                read(&inspectable, "start.md"),
            ]
        })
    );

    let validation = request_json(
        app.clone(),
        "GET",
        "/workspace/api/flows/ops/review/inspectable/validate",
        None,
    )
    .await;
    assert_eq!(validation.0, StatusCode::OK);
    assert_eq!(validation.1["name"], "ops/review/inspectable");
    assert_eq!(
        validation.1["path"],
        json!(spark_common::paths::canonicalize_clean(&inspectable)
            .expect("canonical")
            .to_string_lossy())
    );
    assert_eq!(validation.1["status"], "ok");

    let project_files = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/flows/shared/files{query}"),
        None,
    )
    .await;
    assert_eq!(project_files.0, StatusCode::OK, "{}", project_files.1);
    let project_shared = org_flows.join("shared");
    assert_eq!(project_files.1["name"], "shared");
    assert_eq!(project_files.1["layer"], "org");
    assert_eq!(
        project_files.1["path"],
        json!(spark_common::paths::canonicalize_clean(&project_shared)
            .expect("canonical")
            .to_string_lossy())
    );
    assert_eq!(
        project_files.1["files"],
        json!([
            read(&project_shared, "flow.md"),
            read(&project_shared, "done.md"),
            read(&project_shared, "start.md"),
        ])
    );
    assert!(project_files.1["files"][0]["content"]
        .as_str()
        .expect("content")
        .contains("Project Shared"));
    let bundled_files = request_json(
        app.clone(),
        "GET",
        "/workspace/api/flows/shared/files",
        None,
    )
    .await;
    assert_eq!(bundled_files.1["layer"], "bundled");
    assert!(!bundled_files.1.to_string().contains("Project Shared"));

    let project_validation = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/flows/shared/validate{query}"),
        None,
    )
    .await;
    assert_eq!(project_validation.0, StatusCode::OK);
    assert_eq!(project_validation.1["status"], "ok");
    let roleless = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/flows/roleless/validate{query}"),
        None,
    )
    .await;
    assert_eq!(roleless.0, StatusCode::OK);
    assert_ne!(roleless.1["status"], "ok", "{}", roleless.1);
    assert!(roleless.1.to_string().contains("nobody"), "{}", roleless.1);

    for uri in [
        "/workspace/api/flows/missing/files".to_string(),
        format!("/workspace/api/flows/missing/files{query}"),
        "/workspace/api/flows/roleless/files".to_string(),
    ] {
        let missing = request_json(app.clone(), "GET", &uri, None).await;
        assert_eq!(missing.0, StatusCode::NOT_FOUND, "{uri}: {}", missing.1);
        assert!(missing.1["detail"]
            .as_str()
            .expect("detail")
            .starts_with("Unknown flow: "));
    }
}

#[tokio::test]
async fn workspace_flow_list_says_why_a_flow_does_not_load() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "fine", simple_flow("fine", "Fine"));
    let broken = settings.bundled_dir().join("flows/broken");
    std::fs::create_dir_all(&broken).expect("broken dir");
    std::fs::write(
        broken.join("flow.md"),
        "---\ntype: Flow\nid: broken\ntitle: Broken\nschema_version: '2'\n---\n",
    )
    .expect("flow.md");
    std::fs::write(
        broken.join("start.md"),
        "---\ntype: start\nroutes:\n  next:\n    to: nowhere\n    description: Begin.\n---\n",
    )
    .expect("start.md");
    let app = build_app(settings).expect("app");

    let (status, flows, _) = request_json(app, "GET", "/workspace/api/flows", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(flows[0]["name"], "broken");
    assert!(flows[0]["error"]
        .as_str()
        .expect("the broken flow's error")
        .contains("nowhere"));
    assert_eq!(flows[1]["name"], "fine");
    assert!(flows[1].get("error").is_none());
}

#[tokio::test]
async fn workspace_flow_routes_return_json_errors_for_missing_and_unsafe_names() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let app = build_app(settings).expect("app");

    let missing = request_json(app.clone(), "GET", "/workspace/api/flows/missing", None).await;
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.1, json!({"detail": "Unknown flow: missing"}));

    let escaped = request_json(
        app.clone(),
        "GET",
        "/workspace/api/flows/../escape/files",
        None,
    )
    .await;
    assert_eq!(escaped.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        escaped.1,
        json!({"detail": "Flow name must be a relative path inside the flows directory."})
    );

    let removed = request_text(
        app,
        "PUT",
        "/workspace/api/flows/missing/launch-policy",
        Some("{}"),
    )
    .await;
    assert_eq!(removed.0, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn workspace_definition_routes_show_layers_copies_and_memory_read_only() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir();
    write_flow(&settings, "shared", simple_flow("shared", "shared"));
    write_flow(&settings, "plain", simple_flow("plain", "plain"));
    let role = "---\ntype: Role\n---\n\nYou review.\n";
    std::fs::create_dir_all(bundled.join("roles")).expect("roles dir");
    std::fs::write(bundled.join("roles/reviewer.md"), role).expect("role");
    std::fs::write(bundled.join("roles/coordinator.md"), role).expect("role");
    std::fs::write(bundled.join("roles/editor.md"), role).expect("role");
    std::fs::write(
        bundled.join("roles/watcher.md"),
        "---\ntype: Role\nstanding: true\n---\n\nYou watch.\n",
    )
    .expect("role");

    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project);
    // `shared` is copied unmodified, then bundled moves on; `local` is the
    // project's own and uses the bundled reviewer role.
    let write_org_flow =
        |name: &str, flow: Value| write_flow_at(&org.join("flows").join(name), flow);
    write_org_flow("shared", simple_flow("shared", "shared"));
    write_org_flow("local", reviewed_flow("local"));
    write_flow(&settings, "shared", simple_flow("shared", "Shared v2"));
    std::fs::create_dir_all(org.join("roles")).expect("org roles");
    std::fs::create_dir_all(org.join("model-profiles")).unwrap();
    std::fs::write(
        org.join("model-profiles/review.md"),
        "---\ntype: ModelProfile\ntitle: Review\nmodel: custom\n---\n",
    )
    .unwrap();
    let helper_role = "---\ntype: Role\ntitle: Helper\ndescription: Helps out.\n---\n\nYou help.\n";
    std::fs::write(org.join("roles/helper.md"), helper_role).expect("role");
    let edited_role = "---\ntype: Role\n---\n\nYou edit.\n";
    std::fs::write(org.join("roles/editor.md"), edited_role).expect("copy");
    let memory = spark_common::project::project_storage_dir_for(
        &settings.data_dir,
        &project.to_string_lossy(),
    )
    .expect("storage")
    .join("memory/coordinator");
    std::fs::create_dir_all(memory.join("notes")).expect("memory");
    std::fs::write(memory.join("index.md"), "# Known\n").expect("index");
    std::fs::write(memory.join("notes/a.md"), "note a\n").expect("note");
    let before = walk(&project);

    let app = build_app(settings.clone()).expect("app");
    let query = format!("project_path={}", project.display());
    let get = |uri: String| {
        let app = app.clone();
        async move { request_json(app, "GET", &uri, None).await }
    };

    let (status, list, _) = get(format!("/workspace/api/definitions?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(
        list.as_object().expect("object").keys().collect::<Vec<_>>(),
        ["items"]
    );
    let items = list["items"].as_array().expect("items");
    let find = |kind: &str, name: &str| {
        items
            .iter()
            .find(|item| item["kind"] == kind && item["name"] == name)
            .unwrap_or_else(|| panic!("{kind} {name} in {list}"))
            .clone()
    };
    let shared = find("flow", "shared");
    assert_eq!(
        shared,
        json!({"kind": "flow", "name": "shared", "layer": "project_copy", "path": "flows/shared"})
    );
    assert_eq!(find("flow", "plain")["layer"], "bundled");
    assert_eq!(find("flow", "local")["layer"], "project");
    let profile = find("model_profile", "review");
    assert_eq!(profile["layer"], "project");
    assert_eq!(profile["title"], "Review");
    assert_eq!(profile["settings"]["model"], "custom");
    let (status, profiles, _) = get(format!("/workspace/api/model-profiles?{query}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profiles, json!([profile]));
    let (status, detail, _) = get(format!("/workspace/api/model-profiles/review?{query}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail, profile);
    let helper = find("role", "helper");
    assert_eq!(helper["layer"], "project");
    assert_eq!(helper["title"], "Helper");
    assert_eq!(helper["description"], "Helps out.");
    assert_eq!(helper["standing"], false);
    assert_eq!(helper["live"], Value::Null);
    let reviewer = find("role", "reviewer");
    assert_eq!(reviewer["layer"], "bundled");
    assert_eq!(
        reviewer["usage"],
        json!([{"flow": "local", "node": "review", "label": "review"}])
    );
    // No role is started implicitly, whatever its name.
    let coordinator = find("role", "coordinator");
    assert_eq!(coordinator["usage"], json!([]));
    assert_eq!(coordinator["standing"], false);
    assert_eq!(coordinator["live"], Value::Null);
    let watcher = find("role", "watcher");
    assert_eq!(watcher["standing"], true);
    assert_eq!(watcher["live"], Value::Null);
    assert_eq!(find("role", "editor")["layer"], "project_copy");

    // A project copy carries its diff from today's bundled version.
    let (status, copy, _) = get(format!("/workspace/api/roles/editor/file?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    assert_eq!(copy["layer"], "project_copy");
    assert_eq!(
        copy["files"],
        json!([{"name": "editor.md", "content": edited_role}])
    );
    let diff = copy["bundled_diff"].as_str().expect("diff");
    assert!(
        diff.contains("-You review.") && diff.contains("+You edit."),
        "{diff}"
    );
    let (_, helper, _) = get(format!("/workspace/api/roles/helper/file?{query}")).await;
    assert_eq!(helper["layer"], "project");
    assert_eq!(
        helper["files"],
        json!([{"name": "helper.md", "content": helper_role}])
    );
    assert_eq!(helper["bundled_diff"], Value::Null);
    // Copying the role again makes bundled match the copy.
    std::fs::write(bundled.join("roles/editor.md"), edited_role).expect("role");
    let (_, same, _) = get(format!("/workspace/api/roles/editor/file?{query}")).await;
    assert_eq!(same["bundled_diff"], "");
    // A whitespace-only change to bundled still counts.
    std::fs::write(bundled.join("roles/editor.md"), format!("{edited_role}\n")).expect("role");
    let (_, spaced, _) = get(format!("/workspace/api/roles/editor/file?{query}")).await;
    assert_ne!(spaced["bundled_diff"], "");
    let (status, missing, _) = get(format!("/workspace/api/roles/nobody/file?{query}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");

    let (status, files, _) = get(format!("/workspace/api/roles/coordinator/memory?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{files}");
    assert_eq!(files["files"], json!(["index.md", "notes/a.md"]));
    let (_, note, _) = get(format!(
        "/workspace/api/roles/coordinator/memory?{query}&file=notes/a.md"
    ))
    .await;
    assert_eq!(note["content"], "note a\n");

    // Paths stay inside the definitions, memory and the bundled root.
    for uri in [
        format!("/workspace/api/roles/coordinator/memory?{query}&file=../../flows/shared/flow.md"),
        format!("/workspace/api/roles/coordinator/memory?{query}&file=/etc/passwd"),
        format!("/workspace/api/roles/../memory?{query}&file=flows/shared/flow.md"),
        format!("/workspace/api/roles/..%2Froles%2Freviewer/file?{query}"),
        format!("/workspace/api/roles/..%2Fflows%2Fshared%2Fflow/file?{query}"),
    ] {
        let (status, body, _) = get(uri.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }
    // The organization routes are gone, with no aliases.
    for uri in [
        format!("/workspace/api/org?{query}"),
        format!("/workspace/api/org/item?{query}&kind=role&name=helper"),
        format!("/workspace/api/org/history?{query}&path=flows/shared"),
        format!("/workspace/api/org/memory?{query}&role=coordinator"),
    ] {
        let (status, _, _) = request_text(app.clone(), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
    }
    // Nothing above wrote to the project.
    assert_eq!(walk(&project), before);
}

#[tokio::test]
async fn workspace_definition_routes_surface_user_user_copy_and_project_copy_layers() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir();
    let user = settings.user_definitions_dir();
    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project);

    // Flows covering all five layer states.
    write_flow(
        &settings,
        "bundled-only",
        simple_flow("bundled-only", "Bundled"),
    );
    write_flow(
        &settings,
        "user-override",
        simple_flow("user-override", "Bundled"),
    );
    write_flow(&settings, "all-three", simple_flow("all-three", "Bundled"));
    write_flow_at(&user.join("flows/user-only"), reviewed_flow("user-only"));
    write_flow_at(
        &user.join("flows/user-override"),
        simple_flow("user-override", "User Override"),
    );
    write_flow_at(
        &user.join("flows/user-shadowed-by-project"),
        simple_flow("user-shadowed-by-project", "User"),
    );
    write_flow_at(
        &user.join("flows/all-three"),
        simple_flow("all-three", "User"),
    );
    write_flow_at(
        &org.join("flows/project-only"),
        simple_flow("project-only", "Project"),
    );
    write_flow_at(
        &org.join("flows/user-shadowed-by-project"),
        simple_flow("user-shadowed-by-project", "Project Over User"),
    );
    write_flow_at(
        &org.join("flows/all-three"),
        simple_flow("all-three", "Project Over All"),
    );

    // Roles covering all five layer states.
    std::fs::create_dir_all(bundled.join("roles")).expect("bundled roles");
    std::fs::create_dir_all(user.join("roles")).expect("user roles");
    std::fs::create_dir_all(org.join("roles")).expect("org roles");
    std::fs::write(
        bundled.join("roles/reviewer.md"),
        "---\ntype: Role\ntitle: Bundled Reviewer\n---\n\nBundled reviewer.\n",
    )
    .expect("bundled reviewer");
    std::fs::write(
        bundled.join("roles/author.md"),
        "---\ntype: Role\ntitle: Bundled Author\n---\n\nBundled author.\n",
    )
    .expect("bundled author");
    std::fs::write(
        bundled.join("roles/planner.md"),
        "---\ntype: Role\ntitle: Bundled Planner\n---\n\nBundled planner.\n",
    )
    .expect("bundled planner");
    std::fs::write(
        user.join("roles/author.md"),
        "---\ntype: Role\ntitle: User Author\n---\n\nUser author.\n",
    )
    .expect("user author");
    std::fs::write(
        user.join("roles/planner.md"),
        "---\ntype: Role\ntitle: User Planner\n---\n\nUser planner.\n",
    )
    .expect("user planner");
    std::fs::write(
        user.join("roles/user-only-role.md"),
        "---\ntype: Role\ntitle: User Only\n---\n\nUser only role.\n",
    )
    .expect("user only role");
    std::fs::write(
        user.join("roles/user-then-project.md"),
        "---\ntype: Role\ntitle: User Base\n---\n\nUser base.\n",
    )
    .expect("user base");
    std::fs::write(
        org.join("roles/user-then-project.md"),
        "---\ntype: Role\ntitle: Project Over User\n---\n\nProject over user.\n",
    )
    .expect("project over user");
    std::fs::write(
        org.join("roles/planner.md"),
        "---\ntype: Role\ntitle: Project Planner\n---\n\nProject planner.\n",
    )
    .expect("project planner");
    std::fs::write(
        org.join("roles/project-only-role.md"),
        "---\ntype: Role\ntitle: Project Only\n---\n\nProject only.\n",
    )
    .expect("project only role");

    let app = build_app(settings.clone()).expect("app");
    let query = format!("project_path={}", project.display());
    let get = |uri: String| {
        let app = app.clone();
        async move { request_json(app, "GET", &uri, None).await }
    };

    let (status, list, _) = get(format!("/workspace/api/definitions?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().expect("items");
    let find = |kind: &str, name: &str| {
        items
            .iter()
            .find(|item| item["kind"] == kind && item["name"] == name)
            .unwrap_or_else(|| panic!("{kind} {name} in {list}"))
            .clone()
    };

    assert_eq!(find("flow", "bundled-only")["layer"], "bundled");
    assert_eq!(find("flow", "user-only")["layer"], "user");
    assert_eq!(find("flow", "user-override")["layer"], "user_copy");
    assert_eq!(find("flow", "project-only")["layer"], "project");
    assert_eq!(
        find("flow", "user-shadowed-by-project")["layer"],
        "project_copy"
    );
    assert_eq!(find("flow", "all-three")["layer"], "project_copy");

    // Role usage extracts roles from user-layer flows too.
    assert_eq!(
        find("role", "reviewer")["usage"],
        json!([{"flow": "user-only", "node": "review", "label": "review"}])
    );
    assert_eq!(find("role", "reviewer")["layer"], "bundled");
    assert_eq!(find("role", "user-only-role")["layer"], "user");
    assert_eq!(find("role", "author")["layer"], "user_copy");
    assert_eq!(find("role", "author")["title"], "User Author");
    assert_eq!(find("role", "project-only-role")["layer"], "project");
    assert_eq!(find("role", "user-then-project")["layer"], "project_copy");
    assert_eq!(find("role", "planner")["layer"], "project_copy");
    assert_eq!(find("role", "planner")["title"], "Project Planner");

    // `user_copy` returns the user file and its diff from bundled.
    let (status, user_copy, _) = get(format!("/workspace/api/roles/author/file?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{user_copy}");
    assert_eq!(user_copy["layer"], "user_copy");
    let user_diff = user_copy["bundled_diff"].as_str().expect("user_copy diff");
    assert!(
        user_diff.contains("-Bundled author.") && user_diff.contains("+User author."),
        "{user_diff}"
    );

    // `user` has no bundled file so `bundled_diff` is null.
    let (status, user_only, _) =
        get(format!("/workspace/api/roles/user-only-role/file?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{user_only}");
    assert_eq!(user_only["layer"], "user");
    assert_eq!(user_only["bundled_diff"], Value::Null);

    // `project_copy` shadowing user only (no bundled) has `bundled_diff: null`.
    let (status, proj_over_user, _) = get(format!(
        "/workspace/api/roles/user-then-project/file?{query}"
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{proj_over_user}");
    assert_eq!(proj_over_user["layer"], "project_copy");
    assert_eq!(proj_over_user["bundled_diff"], Value::Null);

    // `project_copy` shadowing user + bundled diffs against bundled.
    let (status, proj_over_all, _) =
        get(format!("/workspace/api/roles/planner/file?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{proj_over_all}");
    assert_eq!(proj_over_all["layer"], "project_copy");
    let planner_diff = proj_over_all["bundled_diff"]
        .as_str()
        .expect("project_copy diff against bundled");
    assert!(
        planner_diff.contains("-Bundled planner.") && planner_diff.contains("+Project planner."),
        "{planner_diff}"
    );

    // When a project's `.spark/definitions` coincides with `$SPARK_HOME/definitions`
    // (as Home does with default `~/.spark`), files unique to that dir are `project`, not `project_copy`.
    let mut home_settings = settings.clone();
    let home = temp.path().join("home");
    home_settings.data_dir = home.join(".spark");
    std::fs::create_dir_all(home_settings.bundled_dir().join("roles")).expect("home bundled");
    std::fs::create_dir_all(home_settings.user_definitions_dir().join("roles")).expect("home defs");
    std::fs::write(
        home_settings.user_definitions_dir().join("roles/solo.md"),
        "---\ntype: Role\n---\n\nSolo.\n",
    )
    .expect("solo");
    let home_app = build_app(home_settings).expect("home app");
    let (status, home_list, _) = request_json(
        home_app,
        "GET",
        &format!("/workspace/api/definitions?project_path={}", home.display()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{home_list}");
    let solo = home_list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["kind"] == "role" && item["name"] == "solo")
        .expect("solo");
    assert_eq!(solo["layer"], "project");
}

#[tokio::test]
async fn workspace_definition_routes_read_wildcard_and_unicode_role_names_literally() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir().join("roles");
    std::fs::create_dir_all(&bundled).expect("roles dir");
    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project);
    std::fs::create_dir_all(org.join("roles")).expect("org roles");
    // `review1` exists too, so a glob `review[1]` would match it.
    for name in ["review1", "review[1]", "réviseur"] {
        let text = format!("---\ntype: Role\n---\n\n{name} reviews.\n");
        std::fs::write(bundled.join(format!("{name}.md")), &text).expect("bundled role");
        std::fs::write(org.join(format!("roles/{name}.md")), &text).expect("copy");
    }
    std::fs::write(
        bundled.join("réviseur.md"),
        "---\ntype: Role\n---\n\nMoved on.\n",
    )
    .expect("bundled moves on");

    let app = build_app(settings).expect("app");
    let query = format!("project_path={}", project.display());
    let get = |uri: String| {
        let app = app.clone();
        async move { request_json(app, "GET", &uri, None).await }
    };
    let (status, bracketed, _) =
        get(format!("/workspace/api/roles/review%5B1%5D/file?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{bracketed}");
    assert_eq!(bracketed["layer"], "project_copy");
    assert_eq!(
        bracketed["files"][0]["content"],
        "---\ntype: Role\n---\n\nreview[1] reviews.\n"
    );
    assert_eq!(bracketed["bundled_diff"], "");

    let (status, unicode, _) =
        get(format!("/workspace/api/roles/r%C3%A9viseur/file?{query}")).await;
    assert_eq!(status, StatusCode::OK, "{unicode}");
    assert_eq!(unicode["layer"], "project_copy");
    assert_eq!(
        unicode["files"],
        json!([{
            "name": "réviseur.md",
            "content": "---\ntype: Role\n---\n\nréviseur reviews.\n",
        }])
    );
    assert!(unicode["bundled_diff"]
        .as_str()
        .expect("diff")
        .contains("-Moved on."));
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_definition_routes_refuse_symlinks_out_of_the_project_and_bundled_roots() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let bundled = settings.bundled_dir();
    write_flow(&settings, "shared", simple_flow("shared", "shared"));
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    std::fs::write(outside.join("secret.md"), "secret\n").expect("secret");
    // An outside flow whose `review` node uses the reviewer role.
    write_flow_at(&outside.join("flow"), reviewed_flow("outside"));
    std::fs::create_dir_all(bundled.join("roles")).expect("bundled roles");
    std::fs::write(
        bundled.join("roles/reviewer.md"),
        "---\ntype: Role\n---\n\nYou review.\n",
    )
    .expect("reviewer");
    symlink(outside.join("secret.md"), bundled.join("roles/bleak.md")).expect("link");
    symlink(outside.join("flow"), bundled.join("flows/linked")).expect("link");

    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project);
    std::fs::create_dir_all(org.join("roles")).expect("org roles");
    symlink(outside.join("secret.md"), org.join("roles/leak.md")).expect("link");
    // A project copy whose node file leads outside, and a linked flow directory.
    let copy = org.join("flows/shared");
    std::fs::create_dir_all(&copy).expect("copy");
    std::fs::copy(bundled.join("flows/shared/flow.md"), copy.join("flow.md")).expect("copy");
    symlink(outside.join("secret.md"), copy.join("node.md")).expect("link");
    symlink(outside.join("flow"), org.join("flows/own")).expect("link");
    // A flow of the org's own whose node file leads outside, and a cycle.
    let nodelink = org.join("flows/nodelink");
    std::fs::create_dir_all(&nodelink).expect("nodelink");
    for file in ["flow.md", "start.md", "done.md"] {
        std::fs::copy(outside.join("flow").join(file), nodelink.join(file)).expect("copy");
    }
    symlink(outside.join("flow/review.md"), nodelink.join("review.md")).expect("link");
    std::fs::create_dir_all(org.join("flows/loop")).expect("loop");
    symlink(org.join("flows"), org.join("flows/loop/back")).expect("link");
    let memory = spark_common::project::project_storage_dir_for(
        &settings.data_dir,
        &project.to_string_lossy(),
    )
    .expect("storage")
    .join("memory");
    std::fs::create_dir_all(&memory).expect("memory");
    symlink(&outside, memory.join("coordinator")).expect("link");

    let app = build_app(settings).expect("app");
    let query = format!("project_path={}", project.display());
    for uri in [
        format!("/workspace/api/roles/leak/file?{query}"),
        format!("/workspace/api/roles/bleak/file?{query}"),
    ] {
        let (status, body, _) = request_json(app.clone(), "GET", &uri, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert!(!body.to_string().contains("secret\\n"), "{uri}: {body}");
    }
    // Listing neither follows escaping directories or cycles nor reads
    // escaping node files.
    let (status, list, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/definitions?{query}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().expect("items");
    let names: Vec<_> = items
        .iter()
        .filter(|item| item["kind"] == "flow")
        .map(|item| item["name"].as_str().expect("name"))
        .collect();
    assert_eq!(names, ["nodelink", "shared"], "{list}");
    let reviewer = items
        .iter()
        .find(|item| item["kind"] == "role" && item["name"] == "reviewer")
        .expect("reviewer");
    assert_eq!(reviewer["usage"], json!([]), "{list}");
    let (status, files, _) = request_json(
        app.clone(),
        "GET",
        &format!("/workspace/api/roles/coordinator/memory?{query}"),
        None,
    )
    .await;
    assert_eq!(
        (status, files["files"].clone()),
        (StatusCode::OK, json!([]))
    );
    let (status, body, _) = request_json(
        app,
        "GET",
        &format!("/workspace/api/roles/coordinator/memory?{query}&file=secret.md"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[cfg(unix)]
#[tokio::test]
async fn workspace_definition_role_titles_never_come_from_outside_the_roots() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "shared", simple_flow("shared", "shared"));
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    for (file, title) in [
        ("project.md", "Outside Project Title"),
        ("bundled.md", "Outside Bundled Title"),
    ] {
        std::fs::write(
            outside.join(file),
            format!("---\ntype: Role\ntitle: {title}\n---\n\nOutside.\n"),
        )
        .expect("outside role");
    }
    let bundled_roles = settings.bundled_dir().join("roles");
    std::fs::create_dir_all(&bundled_roles).expect("bundled roles");
    symlink(
        outside.join("bundled.md"),
        bundled_roles.join("coordinator.md"),
    )
    .expect("link");
    let project = temp.path().join("project");
    let org = spark_common::project::definitions_dir(&project);
    let org_roles = org.join("roles");
    std::fs::create_dir_all(&org_roles).expect("org roles");
    symlink(outside.join("project.md"), org_roles.join("coordinator.md")).expect("link");

    let app = build_app(settings).expect("app");
    let list = || {
        let app = app.clone();
        let uri = format!(
            "/workspace/api/definitions?project_path={}",
            project.display()
        );
        async move {
            let (status, list, _) = request_json(app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{list}");
            list
        }
    };
    let role_title = |list: &Value| {
        list["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["name"] == "coordinator")
            .map(|item| item["title"].clone())
    };
    // Project link escapes; the bundled one, next in line, escapes too.
    let body = list().await;
    assert!(!body.to_string().contains("Outside"), "{body}");
    // Bundled link alone escapes.
    std::fs::remove_file(org_roles.join("coordinator.md")).expect("unlink");
    let body = list().await;
    assert!(!body.to_string().contains("Outside"), "{body}");
    // A role file inside its root still titles the role.
    std::fs::write(
        org_roles.join("coordinator.md"),
        "---\ntype: Role\ntitle: Inside Title\n---\n\nYou coordinate.\n",
    )
    .expect("inside role");
    let body = list().await;
    assert_eq!(role_title(&body), Some(json!("Inside Title")), "{body}");
    assert!(!body.to_string().contains("Outside"), "{body}");
}

#[tokio::test]
async fn workspace_definition_list_writes_nothing_for_an_unseen_project() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    write_flow(&settings, "shared", simple_flow("shared", "shared"));
    let roles = settings.bundled_dir().join("roles");
    std::fs::create_dir_all(&roles).expect("roles");
    std::fs::write(
        roles.join("coordinator.md"),
        "---\ntype: Role\nstanding: true\n---\n\nYou coordinate.\n",
    )
    .expect("role");
    let app = build_app(settings).expect("app");
    let tree = || {
        let mut paths: Vec<_> = walk(temp.path());
        paths.sort();
        paths
    };
    let before = tree();
    let project = temp.path().join("unseen");
    // The app stays open: closing it checkpoints its own database.
    let (status, list, _) = request_json(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/definitions?project_path={}",
            project.display()
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let coordinator = list["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["name"] == "coordinator")
        .expect("coordinator")
        .clone();
    assert_eq!(coordinator["standing"], true);
    assert_eq!(coordinator["live"], Value::Null);
    assert_eq!(tree(), before);
}

#[tokio::test]
async fn workspace_definition_list_writes_nothing_into_a_partial_workspace_data_root() {
    let temp = tempfile::tempdir().expect("tempdir");
    let settings = settings(temp.path());
    let project = temp.path().join("project");
    // A project data root holding only a conversations directory: no
    // project.toml, lock, or other project directories.
    let paths = spark_storage::ProjectRegistry::new(settings.data_dir.clone())
        .project_paths(&project.display().to_string())
        .expect("project paths");
    std::fs::create_dir_all(&paths.conversations_dir).expect("partial root");
    std::fs::write(paths.root.join("note.txt"), "keep\n").expect("note");
    let app = build_app(settings).expect("app");
    let tree = || {
        let mut entries: Vec<_> = walk(temp.path())
            .into_iter()
            .map(|path| {
                let content = std::fs::read(&path).ok();
                (path, content)
            })
            .collect();
        entries.sort();
        entries
    };
    let before = tree();
    // The app stays open: closing it checkpoints its own database.
    let (status, list, _) = request_json(
        app.clone(),
        "GET",
        &format!(
            "/workspace/api/definitions?project_path={}",
            project.display()
        ),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    assert_eq!(tree(), before);
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            let mut paths = vec![path.clone()];
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                paths.extend(walk(&path));
            }
            paths
        })
        .collect()
}

async fn request_json(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value, String) {
    let body_text = body.map(|value| value.to_string());
    let response = request_text(app, method, uri, body_text.as_deref()).await;
    (
        response.0,
        serde_json::from_str(&response.1).expect("json"),
        response.2,
    )
}

async fn request_text(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, String, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let request = builder
        .body(Body::from(body.unwrap_or_default().to_string()))
        .expect("request body");
    let response = app.oneshot(crate::local(request)).await.expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let content_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        String::from_utf8_lossy(&bytes).into_owned(),
        content_type,
    )
}

// ponytail: names here are load-bearing (org copies shadow bundled ones of
// the same name), so flows are written by name rather than `install_flow`.
fn write_flow(settings: &SparkSettings, name: &str, flow: Value) {
    write_flow_at(&settings.bundled_dir().join("flows").join(name), flow);
}

fn write_flow_at(dir: &Path, flow: Value) {
    let flow = serde_json::from_value(flow).expect("flow definition JSON");
    let flow = attractor_dsl::validated_flow(flow).expect("valid flow");
    attractor_dsl::write_flow_dir(dir, &flow).expect("write flow");
}

fn simple_flow(id: &str, title: &str) -> Value {
    json!({
        "schema_version": "2",
        "id": id,
        "title": title,
        "nodes": {
            "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "done", "description": "Enter the first workflow step."}}},
            "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
        }
    })
}

/// A flow whose `review` node uses the reviewer role.
fn reviewed_flow(id: &str) -> Value {
    json!({
        "schema_version": "2",
        "id": id,
        "title": id,
        "nodes": {
            "start": {"kind": "start", "config": {"kind": "start"}, "routes": {"next": {"to": "review", "description": "Enter the first workflow step."}}},
            "review": {
                "kind": "agent_task",
                "role": "reviewer",
                "config": {"kind": "agent_task", "prompt": "Review."},
                "contracts": {"response": "decision_envelope"},
                "routes": {"done": {"to": "done", "description": "The review is complete."}}
            },
            "done": {"kind": "exit", "config": {"kind": "exit", "result": {"name": "completed", "outcome": "success"}}}
        }
    })
}

fn settings(root: &Path) -> SparkSettings {
    crate::isolate_home();
    SparkSettings {
        startup_sources: Default::default(),
        connections: Default::default(),
        agents: Default::default(),
        project_root: root.join("source"),
        data_dir: root.join("spark-home"),
        config_dir: root.join("spark-home/config"),
        runtime_dir: root.join("spark-home/runtime"),
        runs_dir: None,
        ui_dir: None,
        project_roots: Vec::new(),
    }
}
