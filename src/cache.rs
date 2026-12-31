use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::{sync::Mutex, time::timeout};
use tracing::warn;

use crate::{
    directory::Directory,
    ldap::{Ldap, Server},
};

const MAX_AGE: Duration = Duration::from_secs(300);
/// Short, since the replica may lack a change that was just made.
const MAX_AGE_FROM_REPLICA: Duration = Duration::from_secs(15);
/// Leaves time to try the replica before the request times out.
const MASTER_TIMEOUT: Duration = Duration::from_secs(4);

struct Cached {
    expires: Instant,
    directory: Arc<Directory>,
}

#[derive(Default)]
pub struct Cache(Mutex<Option<Cached>>);

impl Cache {
    pub async fn get(&self, ldap: &Ldap) -> Result<Arc<Directory>> {
        // Held while loading, so that simultaneous requests share one load.
        let mut cached = self.0.lock().await;
        if let Some(Cached { expires, directory }) = &*cached
            && Instant::now() < *expires
        {
            return Ok(directory.clone());
        }
        let from_master = timeout(MASTER_TIMEOUT, ldap.directory(Server::Master)).await;
        let (directory, max_age) = match from_master.context("timed out").flatten() {
            Ok(directory) => (directory, MAX_AGE),
            Err(error) => {
                warn!("Loading from the LDAP master failed, trying any server: {error:#}");
                (ldap.directory(Server::Any).await?, MAX_AGE_FROM_REPLICA)
            }
        };
        let directory = Arc::new(directory);
        *cached = Some(Cached { expires: Instant::now() + max_age, directory: directory.clone() });
        Ok(directory)
    }

    pub async fn invalidate(&self) {
        *self.0.lock().await = None;
    }
}
