//! Shared unit-test context construction.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use soramux_core::agent::AgentCatalog;
use soramux_core::ids::SessionId;
use soramux_core::proto::ClusterRef;
use soramux_core::storage::{ClusterRecord, ClusterStore as _};
use soramux_runtime::host::HostDriver;
use soramux_storage::{HOT_FILE, HotStore, SQLITE_FILE, SqliteStore};
use soramux_transport::{LocalEndpoint, PeerIdentity, SessionTokenAuthority};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::adapter_installer::AdapterInstaller;
use crate::context::{Ctx, Federation, OciSettings, SharedCtx, Tunables};
use crate::registry::WebPkiRegistryFetcher;

pub(crate) async fn test_ctx(dir: &Path) -> SharedCtx {
    let sqlite = SqliteStore::open(&dir.join(SQLITE_FILE)).await.unwrap();
    let hot = HotStore::open(&dir.join(HOT_FILE)).unwrap();
    let cluster = ClusterRef {
        cluster_id: "local".to_owned(),
        display_name: "test".to_owned(),
        os: std::env::consts::OS.to_owned(),
        arch: std::env::consts::ARCH.to_owned(),
        ..Default::default()
    };
    sqlite
        .upsert_cluster(&ClusterRecord {
            cluster_ref: cluster.clone(),
            daemon_version: Some("0.1.0".to_owned()),
            created_unix_ms: 1,
            updated_unix_ms: 1,
        })
        .await
        .unwrap();
    let identity = Arc::new(PeerIdentity::load_or_create(dir).unwrap());
    let (_catalog_tx, catalog_rx) = watch::channel(Arc::new(AgentCatalog::builtin_default()));
    let adapter_installer = Arc::new(AdapterInstaller::new(Arc::new(
        WebPkiRegistryFetcher::new().unwrap(),
    )));
    Arc::new(Ctx {
        ns: SessionId::new().to_string(),
        cluster,
        data_dir: dir.to_path_buf(),
        browse_roots: Vec::new(),
        home_dir: Some(dir.to_path_buf()),
        endpoint: LocalEndpoint::Unix(dir.join("d.sock")),
        sqlite,
        hot,
        tokens: SessionTokenAuthority::new().unwrap(),
        web_token: None,
        web_no_auth: false,
        driver: HostDriver::new(),
        oci: OciSettings::default(),
        shutdown: CancellationToken::new(),
        tunables: Tunables {
            session_token_ttl: Duration::from_hours(1),
            agent_start_timeout: Duration::from_secs(10),
            mcp_command: None,
            shutdown_grace: Duration::from_secs(5),
        },
        federation: Federation {
            identity,
            pq_policy: soramux_transport::PeerPqPolicy::default(),
            advertise_url: None,
            pairing_token: None,
            probe_interval: Duration::from_secs(30),
        },
        catalog_rx,
        adapter_installer,
        profile_fs_locks: Mutex::new(HashMap::new()),
    })
}
