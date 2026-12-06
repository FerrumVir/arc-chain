#[tokio::test]
async fn local_rpc_cors_accepts_node_and_chat_web_origins() {
    use axum::body::Body;
    use axum::http::{Request, header};
    use tower::ServiceExt;

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let (node, app) = build_rpc_server_state_and_router(
        Arc::new(StateDB::new()),
        Arc::new(Mempool::new(16)),
        Hash256::ZERO,
        None,
        0,
        Instant::now(),
        Arc::new(AtomicU32::new(0)),
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        1,
        ComputePool::default(),
        None,
        false,
        None,
        Arc::new(crate::native_inference::NativeRequestAdmission::default()),
        Some(shutdown_rx),
        Arc::new(arc_net::transport::TransportWirePolicy::default()),
        crate::twin::TwinConfig::default(),
        false,
        CommunityProfileServing::default(),
        false,
    )
    .unwrap();

    for origin in ["https://node.arc.ai", "https://chat.arc.ai"] {
        let preflight = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri("http://127.0.0.1:9090/inference/auto")
                    .header(header::ORIGIN, origin)
                    .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
                    .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preflight.status(), StatusCode::OK, "{origin}");
        for name in [
            header::ACCESS_CONTROL_ALLOW_ORIGIN,
            header::ACCESS_CONTROL_ALLOW_METHODS,
            header::ACCESS_CONTROL_ALLOW_HEADERS,
        ] {
            assert_eq!(preflight.headers().get(name).unwrap(), "*", "{origin}");
        }
        assert!(
            !preflight
                .headers()
                .contains_key(header::ACCESS_CONTROL_ALLOW_CREDENTIALS)
        );

        for (method, path, body, expected) in [
            ("GET", "/health", "", StatusCode::OK),
            ("POST", "/inference/auto", "{}", StatusCode::BAD_REQUEST),
            (
                "POST",
                "/inference/auto",
                r#"{"input":"hello","max_tokens":1}"#,
                StatusCode::SERVICE_UNAVAILABLE,
            ),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(format!("http://127.0.0.1:9090{path}"))
                        .header(header::ORIGIN, origin)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{origin} {method} {path}");
            assert_eq!(
                response
                    .headers()
                    .get(header::ACCESS_CONTROL_ALLOW_ORIGIN)
                    .unwrap(),
                "*",
                "{origin} {method} {path}"
            );
        }
    }

    shutdown_tx.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(5), join_node_runtime_tasks(&node))
        .await
        .unwrap()
        .unwrap();
}
