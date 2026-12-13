use arc_crypto::Hash256;
use arc_state::StateDB;
use arc_types::agent_registry::{AgentRecord, agent_id, valid_agent_slug};
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub(super) fn routes<S: Clone + Send + Sync + 'static>(state: Arc<StateDB>) -> Router<S> {
    Router::new()
        .route("/agent/registry", get(registry))
        .route("/agent/{slug_or_id}", get(agent))
        .with_state(state)
}

#[derive(Deserialize)]
struct RegistryQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}

fn record_json(record: AgentRecord) -> Value {
    json!({
        "agent_id": Hash256(record.agent_id).to_hex(),
        "slug": record.slug,
        "uri": record.uri(),
        "owner_pubkey_hash": record.owner_pubkey_hash.map(|hash| Hash256(hash).to_hex()),
        "creator": Hash256(record.creator).to_hex(),
        "manifest_hash": Hash256(record.manifest_hash).to_hex(),
        "memory_root": Hash256(record.memory_root).to_hex(),
        "version": record.version.to_string(),
        "fuel_balance_units": record.fuel_balance_units.to_string(),
        "status": record.status,
        "public_calls_total": record.public_calls_total.to_string(),
        "public_markup_bps": record.public_markup_bps,
    })
}

async fn registry(
    State(state): State<Arc<StateDB>>,
    Query(query): Query<RegistryQuery>,
) -> Result<Json<Value>, StatusCode> {
    let limit = query.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let after = query
        .cursor
        .as_deref()
        .map(Hash256::from_hex)
        .transpose()
        .map_err(|_| StatusCode::BAD_REQUEST)?
        .map(|hash| hash.0);
    let page = state
        .agent_registry_page(after, limit)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        json!({"agents": page.agents.into_iter().map(record_json).collect::<Vec<_>>(), "next_cursor": page.next_cursor}),
    ))
}

async fn agent(
    State(state): State<Arc<StateDB>>,
    Path(slug_or_id): Path<String>,
) -> Result<Json<Value>, StatusCode> {
    let id = if valid_agent_slug(&slug_or_id) {
        agent_id(&slug_or_id)
    } else {
        Hash256::from_hex(slug_or_id.strip_prefix("0x").unwrap_or(&slug_or_id))
            .map_err(|_| StatusCode::BAD_REQUEST)?
            .0
    };
    state
        .agent_record(&id)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .map(record_json)
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arc_crypto::KeyPair;
    use arc_types::{Transaction, TxBody, TxType, agent_registry::*};
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn registry_routes_read_committed_records_and_reject_invalid_requests() {
        let owner = KeyPair::generate_ml_dsa();
        let state = Arc::new(StateDB::with_genesis(&[(
            owner.address(),
            10 * MIN_AGENT_DEPOSIT,
        )]));
        for (nonce, slug) in ["agent-one", "agent-two"].into_iter().enumerate() {
            let mut tx =
                Transaction::new_transfer(owner.address(), owner.address(), 0, nonce as u64);
            tx.tx_type = TxType::AgentRegistry;
            tx.body = TxBody::AgentRegistry(AgentRegistryBody {
                chain_domain: agent_registry_domain(),
                operation: AgentOperation::RegisterAgent {
                    slug: slug.into(),
                    manifest_hash: [1; 32],
                    memory_root: [2; 32],
                    fuel_deposit: MIN_AGENT_DEPOSIT,
                    public_markup_bps: DEFAULT_AGENT_MARKUP_BPS,
                },
            });
            tx.fee = 1;
            tx.sign(&owner).unwrap();
            let (_, receipts) = state
                .execute_block_verified(&[tx], owner.address())
                .unwrap();
            assert!(receipts[0].success);
        }
        let root = state.get_state_root();
        let app = routes::<()>(state.clone());
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/agent/registry?limit=1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let page: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(page["agents"].as_array().unwrap().len(), 1);
        let cursor = page["next_cursor"].as_str().unwrap();
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/agent/registry?limit=1&cursor={cursor}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let second: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        assert_ne!(
            page["agents"][0]["agent_id"],
            second["agents"][0]["agent_id"]
        );
        assert!(second["next_cursor"].is_null());
        for path in [
            "/agent/agent-one".to_string(),
            format!("/agent/{}", Hash256(agent_id("agent-one")).to_hex()),
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let value: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap())
                    .unwrap();
            assert_eq!(value["uri"], "arc://agent-one");
            assert_eq!(value["fuel_balance_units"], MIN_AGENT_DEPOSIT.to_string());
        }
        for (path, expected) in [
            ("/agent/registry?limit=0", StatusCode::BAD_REQUEST),
            ("/agent/registry?limit=101", StatusCode::BAD_REQUEST),
            ("/agent/registry?cursor=bad", StatusCode::BAD_REQUEST),
            ("/agent/UNKNOWN", StatusCode::BAD_REQUEST),
            ("/agent/unknown-agent", StatusCode::NOT_FOUND),
        ] {
            let response = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), expected, "{path}");
        }
        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/agent/registry")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(state.get_state_root(), root);
    }
}
