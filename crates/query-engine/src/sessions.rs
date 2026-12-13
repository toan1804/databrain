//! Sessions per tab (the AI's sandboxed ones too), idle disconnects,
//! manual commit and transactions, the metadata and indexing sessions.

use super::*;
use databrain_connector_core::TxState;

/// How long the background catalog session stays open unused.
pub(crate) const SCAN_IDLE: Duration = Duration::from_secs(120);

impl QueryEngine {
    pub(crate) async fn session(&self, connection_id: &str, tab_id: &str) -> Result<Arc<dyn Session>> {
        self.session_for(connection_id, tab_id, Origin::User).await
    }

    /// Whether SQL from `origin` runs in a sandboxed session on this
    /// connection: AI and MCP on DuckDB, unless the connection lets the AI
    /// access files and the network.
    pub(crate) fn sandboxed(&self, connection_id: &str, origin: Origin) -> Result<bool> {
        if !matches!(origin, Origin::Ai | Origin::Mcp) {
            return Ok(false);
        }
        let p = self.workspace.get_connection(connection_id)?;
        Ok(p.config.kind == databrain_connector_core::ConnectorKind::Duckdb && !p.ai_policy.external_access)
    }

    /// The session of `tab_id` for SQL from `origin` (see [`Self::sandboxed`]).
    pub(crate) async fn session_for(&self, connection_id: &str, tab_id: &str, origin: Origin) -> Result<Arc<dyn Session>> {
        self.session_traced(connection_id, tab_id, origin, &mut crate::trace::SessionTrace::default(), &|_| {}).await
    }

    /// [`Self::session_for`], saying in `trace` how the session was got
    /// (cached, or opened and what that took), and to `step` each step of
    /// opening it as it begins.
    pub(crate) async fn session_traced(
        &self,
        connection_id: &str,
        tab_id: &str,
        origin: Origin,
        trace: &mut crate::trace::SessionTrace,
        step: &(dyn Fn(crate::trace::SessionStep) + Sync),
    ) -> Result<Arc<dyn Session>> {
        use crate::trace::SessionStep;
        let us = |from: Instant| Some(from.elapsed().as_micros() as u64);
        let sandbox = self.sandboxed(connection_id, origin)?;
        let key = (connection_id.to_string(), tab_id.to_string());
        {
            let mut g = self.sessions.lock();
            match g.get(&key) {
                // A session opened without the sandbox is never used for it.
                Some(s) if sandbox && !s.sandboxed => {
                    g.remove(&key);
                }
                Some(s) => {
                    *s.last_used.lock() = Instant::now();
                    trace.cached = true;
                    return Ok(s.session.clone());
                }
                None => {}
            }
        }
        let gate = ConnectGate::enter(&self.connecting, &key);
        let waited = Instant::now();
        let _g = match gate.gate.try_lock() {
            Ok(g) => g,
            Err(_) => {
                step(SessionStep::Wait);
                gate.gate.lock().await
            }
        };
        trace.wait_us = us(waited).filter(|w| *w >= 1000);
        // Another caller opened it meanwhile.
        if let Some(s) = self.sessions.lock().get(&key).filter(|s| s.sandboxed || !sandbox) {
            trace.cached = true;
            return Ok(s.session.clone());
        }
        let mut profile = self.workspace.get_connection(connection_id)?;
        profile.config = profile.config.normalized();
        if profile.config.kind == databrain_connector_core::ConnectorKind::Duckdb && profile.config.file_path.as_deref().is_some_and(|f| !f.trim().is_empty()) {
            // One database instance per file: a sandboxed one and an open
            // one can't share it. Close the idle sessions of the other kind
            // that hold no state (the assistant's, or the explorer's).
            self.drop_sessions(|(c, t), live| {
                let other = c == connection_id && live.sandboxed != sandbox;
                // The assistant's sessions (sandboxed) and catalog-only ones.
                let stateless = !sandbox || SessionRole::parse(t).catalog_only();
                other && stateless && Arc::strong_count(&live.session) == 1 && !live.session.in_transaction()
            });
        }
        if sandbox {
            profile.config.options.insert(databrain_connector_core::SANDBOX_OPTION.into(), "1".into());
        }
        let connector = self.registry.get(profile.config.kind)?;
        let creds = self.credentials(&profile)?;
        let prepared = Instant::now();
        step(SessionStep::Prepare);
        connector.prepare(&profile.config).await?;
        self.preflight(&profile.config).await?;
        trace.prepare_us = us(prepared);
        let kind = profile.config.kind;
        // Reaching and signing in to the server is bounded like "Test
        // connection": a server that accepts the socket and never finishes
        // the handshake fails with a message instead of a spinner. Not for
        // browser sign-in (the user may take a while) or local files.
        let limit = (!profile.config.auth.is_interactive() && !kind.traits().local).then(|| self.connect_timeout_for(&profile.config));
        // What each step took, set as it ends (the step that timed out has none).
        let steps = parking_lot::Mutex::new(crate::trace::SessionTrace::default());
        let reach = async {
            let t = Instant::now();
            if profile.config.ssh.is_some() {
                step(SessionStep::Tunnel);
            }
            let (cfg, tunnel) = self.tunnel(&profile.config, Some(&profile.id), None).await?;
            if profile.config.ssh.is_some() {
                steps.lock().tunnel_us = us(t);
            }
            let t = Instant::now();
            step(SessionStep::Credentials);
            self.read_stored_secret(&profile, creds.as_ref()).await?;
            steps.lock().credentials_us = us(t);
            let t = Instant::now();
            step(SessionStep::Connect);
            let connected = match connector.connect(&cfg, creds.clone()).await {
                Err(e) if e.kind == ErrorKind::Auth => {
                    // Expired/revoked token: refresh once and retry.
                    tracing::info!(connection = connection_id, ?kind, "sign-in refused, refreshing credentials once");
                    creds.invalidate().await;
                    connector.connect(&cfg, creds.clone()).await
                }
                r => r,
            };
            steps.lock().connect_us = us(t);
            Ok::<_, EngineError>((connected, tunnel))
        };
        let started = Instant::now();
        let reached = match limit {
            None => Some(reach.await),
            Some(d) => tokio::time::timeout(d, reach).await.ok(),
        };
        let t = steps.into_inner();
        (trace.tunnel_us, trace.credentials_us, trace.connect_us) = (t.tunnel_us, t.credentials_us, t.connect_us);
        let Some(reached) = reached else {
            let secs = limit.unwrap_or_default().as_secs();
            tracing::warn!(connection = connection_id, ?kind, tab = tab_id, secs, "connect timed out");
            return Err(EngineError::new(
                "connection",
                format!(
                    "No connection to \"{}\" after {secs} s: the server did not finish the handshake/sign-in (check host, port, SSL and firewall; Settings → Queries → Connecting sets the limit)",
                    profile.name
                ),
            ));
        };
        let (connected, tunnel) = reached?;
        let session: Arc<dyn Session> = match connected {
            Ok(s) => {
                tracing::info!(connection = connection_id, ?kind, tab = tab_id, sandbox, ms = started.elapsed().as_millis() as u64, "connected");
                if let Some(f) = s.detected_flavor() {
                    self.remember_flavor(connection_id, f);
                }
                Arc::from(s)
            }
            Err(e) => {
                let e = crate::connect::through_tunnel(e, tunnel.as_deref());
                tracing::warn!(connection = connection_id, ?kind, tab = tab_id, error = %e.message, "connection failed");
                return Err(e.into());
            }
        };
        // "Find runs again on the server": the session's id there, read once
        // now (traces on), so Server details finds its runs after it closes.
        let server_id =
            if self.traced() && crate::blocking(|| self.workspace.trace_session_ids()) { self.read_server_id(kind, session.as_ref()).await } else { None };
        self.sessions.lock().insert(
            key,
            Live {
                session: session.clone(),
                _tunnel: tunnel,
                sandboxed: sandbox,
                last_used: parking_lot::Mutex::new(Instant::now()),
                server_id: parking_lot::Mutex::new(server_id),
            },
        );
        Ok(session)
    }

    /// The id of session `key` on its server, when read (at open with "Find
    /// runs again on the server", or by [`Self::session_server_id`]).
    pub(crate) fn server_id_of(&self, key: &SessionKey) -> Option<String> {
        self.sessions.lock().get(key).and_then(|l| l.server_id.lock().clone())
    }

    /// The id on the server of the session `session_key` of `connection_id`
    /// uses, read now if it wasn't (the live tests check `session_id_sql`
    /// with it; Server details doesn't: the read would change what the
    /// session says of its last statement). `None`:
    /// no such session open, or the database has no such id. Refused while
    /// a statement runs in that session (the read never runs beside one).
    pub async fn session_server_id(&self, connection_id: &str, session_key: &str) -> Result<Option<String>> {
        let key = (connection_id.to_string(), session_key.to_string());
        let Some(session) = self.sessions.lock().get(&key).map(|l| l.session.clone()) else { return Ok(None) };
        if let Some(id) = self.server_id_of(&key) {
            return Ok(Some(id));
        }
        let kind = self.workspace.get_connection(connection_id)?.config.kind;
        if session_id_sql(kind).is_none() {
            return Ok(None);
        }
        let _held = self.claim(connection_id, session_key, CancellationToken::new(), "A query is running in this session: try again when it ends")?;
        let id = self.read_server_id(kind, session.as_ref()).await;
        // Kept on that session only (the tab may have opened another meanwhile).
        if let Some(l) = self.sessions.lock().get(&key).filter(|l| Arc::ptr_eq(&l.session, &session)) {
            *l.server_id.lock() = id.clone();
        }
        Ok(id)
    }

    /// Read the session's id on the server: one small query, a few seconds
    /// at most; `None` on any failure (nothing depends on it).
    async fn read_server_id(&self, kind: databrain_connector_core::ConnectorKind, session: &dyn Session) -> Option<String> {
        let sql = session_id_sql(kind)?;
        #[cfg(test)]
        self.session_id_reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let read = async {
            let out = session.execute(Statement::internal(sql), ExecOptions::default()).await.ok()?.collect().await.ok()?;
            let b = out.batches.first()?;
            let col = databrain_connector_core::arrow::util::display::ArrayFormatter::try_new(b.column(0).as_ref(), &Default::default()).ok()?;
            (b.num_rows() > 0).then(|| col.value(0).to_string()).filter(|v| !v.is_empty())
        };
        tokio::time::timeout(Duration::from_secs(5), read).await.ok().flatten()
    }

    /// Stored secrets are read before connecting, within the connect time
    /// limit: the OS keychain can wait on a permission prompt (another
    /// binary, e.g. databrain-mcp, reading an item the app saved), which
    /// inside the driver's connect would look like a hang with no message.
    /// Read errors are left to the connector, which reports them in context.
    async fn read_stored_secret(&self, profile: &ConnectionProfile, creds: &dyn databrain_auth::CredentialSource) -> Result<()> {
        use databrain_auth::AuthMethod as A;
        if !matches!(profile.config.auth, A::Password { .. } | A::ApiToken { .. } | A::KeyPair { .. }) {
            return Ok(());
        }
        let limit = self.connect_timeout_for(&profile.config);
        if tokio::time::timeout(limit, creds.get()).await.is_err() {
            return Err(EngineError::new(
                "timeout",
                format!(
                    "Reading the credentials of \"{}\" from the credential store took more than {} s. A keychain access prompt may be waiting: allow DataBrain (or databrain-mcp) to read them, or keep secrets in the local vault instead (Settings)",
                    profile.name,
                    limit.as_secs()
                ),
            ));
        }
        Ok(())
    }

    pub(crate) fn drop_session(&self, connection_id: &str, tab_id: &str) {
        let gone = self.sessions.lock().remove(&(connection_id.to_string(), tab_id.to_string()));
        drop(gone); // after the lock: a connector's drop may take a while
    }

    /// Drop the session of `tab` only if it is still `s` (not one another
    /// caller opened since).
    pub(crate) fn drop_session_if(&self, connection_id: &str, tab_id: &str, s: &Arc<dyn Session>) {
        let gone = {
            let mut g = self.sessions.lock();
            let key = (connection_id.to_string(), tab_id.to_string());
            if g.get(&key).is_some_and(|l| Arc::ptr_eq(&l.session, s)) { g.remove(&key) } else { None }
        };
        drop(gone);
    }

    /// Remove the sessions `drop` picks; they are dropped after the lock is
    /// released (a connector's drop may block on the network). Returns how
    /// many.
    pub(crate) fn drop_sessions(&self, mut pick: impl FnMut(&SessionKey, &Live) -> bool) -> usize {
        let gone: Vec<(SessionKey, Live)> = self.sessions.lock().extract_if(|k, l| pick(k, l)).collect();
        gone.len()
    }

    /// Close sessions unused for `idle` (their connections go back to the
    /// server; the next statement reconnects). Kept: sessions with a running
    /// statement, an open transaction, or still referenced elsewhere (an
    /// export or catalog call in progress). Returns how many were closed.
    pub fn close_idle(&self, idle: Duration) -> usize {
        self.close_idle_with(Some(idle))
    }

    /// Close idle sessions, each connection after its own idle time (its
    /// `idle_disconnect_minutes` option; `0` = never), else after `default`
    /// (`None` = never). Returns how many were closed.
    pub fn close_idle_with(&self, default: Option<Duration>) -> usize {
        let busy: Vec<String> = self.jobs.lock().values().map(|j| j.session_key.clone()).collect();
        let now = Instant::now();
        let ids: std::collections::HashSet<String> = self.sessions.lock().keys().map(|(c, _)| c.clone()).collect();
        let limits: HashMap<String, Option<Duration>> = ids
            .into_iter()
            .map(|c| {
                let own = self
                    .workspace
                    .get_connection(&c)
                    .ok()
                    .and_then(|p| p.config.opt(databrain_connector_core::IDLE_DISCONNECT_OPTION).and_then(|v| v.trim().parse::<u64>().ok()));
                let limit = match own {
                    Some(0) => None,
                    Some(m) => Some(minutes(m)),
                    None => default,
                };
                (c, limit)
            })
            .collect();
        self.drop_sessions(|(c, key), live| {
            let in_use = busy.contains(key) || Arc::strong_count(&live.session) > 1;
            if in_use {
                return false;
            }
            // The background catalog session goes soon after its work, idle
            // disconnect or not: on a server with a per-user session limit
            // it would otherwise hold a slot a query tab needs. It only reads
            // the catalog, so no transaction of the user's is in it.
            if SessionRole::parse(key) == SessionRole::Scan {
                return now.duration_since(*live.last_used.lock()) >= SCAN_IDLE;
            }
            if live.session.in_transaction() {
                return false;
            }
            // A load's or export's session nobody uses any more (its owner
            // ended without closing it): nothing comes back to it.
            if SessionRole::parse(key).one_off() {
                return true;
            }
            let Some(idle) = limits.get(c).copied().flatten() else { return false };
            now.duration_since(*live.last_used.lock()) >= idle
        })
    }

    /// The idle time after which sessions close ([`IDLE_DISCONNECT_SETTING`]); `None` = never.
    pub fn idle_disconnect(&self) -> Option<Duration> {
        let minutes = self.workspace.get_setting(IDLE_DISCONNECT_SETTING).ok().flatten().and_then(|v| v.as_u64()).unwrap_or(IDLE_DISCONNECT_DEFAULT_MINUTES);
        (minutes > 0).then(|| self::minutes(minutes))
    }

    /// Close every session of a connection (after editing or deleting it).
    /// Running statements on it are stopped: a script's next statement
    /// would otherwise reconnect and run outside the transaction it began.
    pub fn disconnect(&self, connection_id: &str) {
        self.forget_descriptions(connection_id);
        for j in self.jobs.lock().values_mut().filter(|j| j.connection_id == connection_id) {
            j.asked_to_stop(crate::trace::StopBy::Disconnected);
            j.cancel.cancel();
        }
        self.drop_sessions(|(c, _), _| c == connection_id);
    }

    /// Sign in again on the next call (the explorer's Refresh): closes the
    /// connection's catalog sessions (the user's and the background's), and its tab sessions
    /// that have no running statement, no open transaction and are not in
    /// use elsewhere (their next statement reconnects, as after an idle
    /// disconnect). Needed for rights the server applies to new sessions
    /// only, such as Oracle roles granted since the login. Returns how many
    /// sessions were closed.
    pub fn reconnect(&self, connection_id: &str) -> usize {
        self.forget_descriptions(connection_id);
        let busy: Vec<String> = self.jobs.lock().values().map(|j| j.session_key.clone()).collect();
        self.drop_sessions(|(c, key), live| {
            if c != connection_id {
                return false;
            }
            // A catalog call still running keeps its handle; the map forgets it.
            if matches!(SessionRole::parse(key), SessionRole::Meta | SessionRole::Scan) {
                return true;
            }
            !(busy.contains(key) || Arc::strong_count(&live.session) > 1 || live.session.in_transaction())
        })
    }

    /// A session on a separate tab, for tests that set up data.
    #[doc(hidden)]
    /// Open (sign in) the session a run on `tab_id` will use, before the
    /// run: its error is the connection's (unreachable, refused sign-in),
    /// never a statement's, and the run then reuses the session.
    pub async fn open_session(&self, connection_id: &str, tab_id: &str, origin: Origin) -> Result<()> {
        self.session_for(connection_id, tab_id, origin).await.map(|_| ())
    }

    pub async fn session_for_tests(&self, connection_id: &str) -> Result<Arc<dyn Session>> {
        self.session(connection_id, &SessionRole::Tests.key()).await
    }

    /// Connection ids that currently have at least one open session.
    pub fn connected_ids(&self) -> Vec<String> {
        let mut v: Vec<String> = self.sessions.lock().keys().map(|(c, _)| c.clone()).collect();
        v.sort();
        v.dedup();
        v
    }

    /// The keys of the sessions open on `connection_id`, sorted (what a
    /// test checks of which sessions a run opened and a close released).
    pub fn session_keys(&self, connection_id: &str) -> Vec<String> {
        let mut v: Vec<String> = self.sessions.lock().keys().filter(|(c, _)| c == connection_id).map(|(_, t)| t.clone()).collect();
        v.sort();
        v
    }

    /// Release the session and results that belong to a closed tab.
    pub fn close_tab(&self, tab_id: &str) {
        {
            let mut jobs = self.jobs.lock();
            for j in jobs.values_mut().filter(|j| j.tab_id == tab_id || j.session_key == tab_id) {
                j.asked_to_stop(crate::trace::StopBy::TabClosed);
                j.cancel.cancel();
                // Its own tab: what it still outputs is freed when it ends.
                j.tab_closed |= j.tab_id == tab_id;
            }
        }
        self.drop_sessions(|(_, t), _| SessionRole::parse(t).belongs_to(tab_id));
        self.outputs.close_tab(tab_id);
        self.outputs_changed();
    }

    /// Whether a run, export or other work holds `key` (as its tab or its
    /// session) right now.
    pub fn in_use(&self, key: &str) -> bool {
        self.jobs.lock().values().any(|j| j.tab_id == key || j.session_key == key)
    }

    /// Claim the session `session_key` like a running query until the
    /// returned [`Claim`] drops: a run, edit, plan, Commit/Rollback or
    /// export can't start on it meanwhile (checked and claimed under one
    /// lock), and closing the tab cancels `cancel`. `busy` is the message
    /// when something already holds it.
    pub(crate) fn claim(&self, connection_id: &str, session_key: &str, cancel: CancellationToken, busy: &str) -> Result<Claim<'_>> {
        self.claim_as(connection_id, session_key, session_key, format!("claim:{}", uuid::Uuid::new_v4()), cancel, busy)
    }

    /// [`Self::claim`] as entry `id` for run key `tab_id` on session
    /// `session_key` (a run: its job id; notebook cells share a session):
    /// busy when anything holds either.
    pub(crate) fn claim_as(
        &self,
        connection_id: &str,
        tab_id: &str,
        session_key: &str,
        id: String,
        cancel: CancellationToken,
        busy: &str,
    ) -> Result<Claim<'_>> {
        let mut jobs = self.jobs.lock();
        if jobs.values().any(|j| [j.tab_id.as_str(), j.session_key.as_str()].iter().any(|k| *k == tab_id || *k == session_key)) {
            return Err(EngineError::new("busy", busy));
        }
        jobs.insert(
            id.clone(),
            JobHandle {
                connection_id: connection_id.to_string(),
                tab_id: tab_id.to_string(),
                session_key: session_key.to_string(),
                cancel,
                tab_closed: false,
                run: None,
            },
        );
        Ok(Claim { engine: self, id, kept: false })
    }

    // -------------------------------------------------------------- transactions

    /// Manual commit on or off for a session key (a tab).
    pub fn set_manual_commit(&self, session_key: &str, manual: bool) {
        let mut g = self.manual_commit.lock();
        if manual {
            g.insert(session_key.to_string());
        } else {
            g.remove(session_key);
        }
    }

    pub fn is_manual_commit(&self, session_key: &str) -> bool {
        self.manual_commit.lock().contains(session_key)
    }

    /// The session `session_key` of a connection has an open transaction
    /// (false when it isn't connected or the connector can't tell).
    pub fn in_transaction(&self, connection_id: &str, session_key: &str) -> bool {
        self.sessions.lock().get(&(connection_id.to_string(), session_key.to_string())).is_some_and(|l| l.session.transaction_state() == TxState::Open)
    }

    /// COMMIT or ROLLBACK the session's transaction. Returns whether one is
    /// still open afterwards. Nothing happens without a session.
    pub async fn end_transaction(&self, connection_id: &str, session_key: &str, commit: bool) -> Result<bool> {
        let hold = Hold::session(session_key, CancellationToken::new(), "A query is running in this tab: wait for it or stop it first");
        let (_, _claim) = self.guarded_or_refuse(connection_id, Some(hold), Intent::EndTransaction)?;
        let Some(session) = self.sessions.lock().get(&(connection_id.to_string(), session_key.to_string())).map(|l| l.session.clone()) else {
            return Ok(false);
        };
        let tx = session.kind().traits().transactions;
        let sql = match (tx, commit) {
            (Some(t), true) => t.commit,
            (Some(t), false) => t.rollback,
            (None, true) => "COMMIT",
            (None, false) => "ROLLBACK",
        };
        // SQL Server nests BEGIN TRAN: each COMMIT ends one level.
        let ended = async {
            for _ in 0..32 {
                session.execute(Statement::internal(sql), ExecOptions::default()).await?.collect().await?;
                // Only a known open one: an unknown state would repeat COMMIT 32 times.
                if !commit || session.transaction_state() != TxState::Open {
                    break;
                }
            }
            Ok::<(), EngineError>(())
        }
        .await;
        // DDL in it (manual commit) is now what other sessions see: what
        // they described while it was open is old. Even after an error.
        if commit {
            self.tables_may_have_changed(connection_id);
        }
        ended?;
        Ok(session.transaction_state() == TxState::Open)
    }

    /// Manual commit: open a transaction before a write when none is open.
    /// True when it got the session (manual commit, a write): the time it
    /// took is the trace's `begin` phase.
    /// `stmt` is a write on a manual-commit session, where
    /// [`Self::begin_if_manual`] may send BEGIN first.
    pub(crate) fn may_begin(&self, req: &RunRequest, kind: databrain_connector_core::ConnectorKind, stmt: &PlannedStatement) -> bool {
        use databrain_connector_core::sql::StatementKind as K;
        let write = match stmt.classification().kind {
            K::Dml => true,
            // MySQL commits DDL at once; elsewhere DDL is transactional.
            K::Ddl => kind != databrain_connector_core::ConnectorKind::Mysql,
            _ => false,
        };
        write && edit::apply_style(kind).is_some() && self.is_manual_commit(req.session_key())
    }

    pub(crate) async fn begin_if_manual(
        &self,
        req: &RunRequest,
        kind: databrain_connector_core::ConnectorKind,
        stmt: &PlannedStatement,
        cancel: &CancellationToken,
        // Says the session's steps (it may open it).
        clock: &crate::trace::Clock,
    ) -> Result<bool> {
        if !self.may_begin(req, kind, stmt) {
            return Ok(false);
        }
        let Some((begin, _, _)) = edit::apply_style(kind) else { return Ok(false) };
        // Stop is honored while connecting or signing in.
        let step = |s| clock.step(s);
        let mut how = crate::trace::SessionTrace::default();
        let session = tokio::select! {
            s = self.session_traced(&req.connection_id, req.session_key(), req.origin, &mut how, &step) => s?,
            _ = cancel.cancelled() => return Err(databrain_connector_core::ConnectorError::cancelled().into()),
        };
        let state = session.transaction_state();
        if state == TxState::Open {
            return Ok(true);
        }
        // `Unknown` comes from a heuristic over statement text: before
        // skipping BEGIN, the server confirms writes open a transaction by
        // themselves (else this write would commit at once).
        if !needs_begin(kind, state) && implicit_transactions_on(kind, session.as_ref()).await {
            return Ok(true);
        }
        session.execute(Statement::internal(begin), ExecOptions::default()).await?.collect().await?;
        Ok(true)
    }

    // -------------------------------------------------------------- metadata

    pub(crate) async fn with_meta<T, F, Fut>(&self, connection_id: &str, f: F) -> Result<T>
    where
        F: Fn(Arc<dyn Session>) -> Fut,
        Fut: std::future::Future<Output = databrain_connector_core::Result<T>>,
    {
        self.with_tab(connection_id, &meta_tab(), f).await
    }

    pub(crate) async fn with_tab<T, F, Fut>(&self, connection_id: &str, tab: &str, f: F) -> Result<T>
    where
        F: Fn(Arc<dyn Session>) -> Fut,
        Fut: std::future::Future<Output = databrain_connector_core::Result<T>>,
    {
        let s = self.session(connection_id, tab).await?;
        match f(s.clone()).await {
            Ok(v) => Ok(v),
            Err(e) if e.kind == ErrorKind::Connection => {
                // Stale connection: reconnect once (dropping only this
                // session: another caller may have reconnected already).
                self.drop_session_if(connection_id, tab, &s);
                drop(s);
                let s = self.session(connection_id, tab).await?;
                Ok(f(s).await?)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Session for the explorer's background catalog work ([`Lane::Background`]):
    /// its own for server databases; local files share the metadata session
    /// (one handle per file), as indexing does.
    pub(crate) fn scan_tab(&self, connection_id: &str) -> String {
        match self.workspace.get_connection(connection_id).map(|p| p.config.kind) {
            Ok(k) if !k.traits().local => SessionRole::Scan.key(),
            _ => meta_tab(),
        }
    }

    /// The catalog session for `lane`.
    pub(crate) fn lane_tab(&self, connection_id: &str, lane: Lane) -> String {
        match lane {
            Lane::User => meta_tab(),
            Lane::Background => self.scan_tab(connection_id),
        }
    }

    /// [`Self::with_tab`] on `lane`'s catalog session. When the background
    /// session can't be opened (a server's per-user session limit, say),
    /// the work runs on the user's, as before there were two.
    pub(crate) async fn with_lane<T, F, Fut>(&self, connection_id: &str, lane: Lane, f: F) -> Result<T>
    where
        F: Fn(Arc<dyn Session>) -> Fut,
        Fut: std::future::Future<Output = databrain_connector_core::Result<T>>,
    {
        let mut tab = self.lane_tab(connection_id, lane);
        if tab != meta_tab() && self.session(connection_id, &tab).await.is_err() {
            tab = meta_tab();
        }
        self.with_tab(connection_id, &tab, f).await
    }

    /// Session used by AI indexing: its own for server databases; local
    /// files (SQLite, DuckDB) share the metadata session (one handle per file).
    pub(crate) fn index_tab(&self, connection_id: &str) -> String {
        match self.workspace.get_connection(connection_id).map(|p| p.config.kind) {
            Ok(k) if !k.traits().local => SessionRole::Index.key(),
            _ => meta_tab(),
        }
    }

    /// Close indexing's session (after a run or a cancel). Dropping it ends
    /// the server session, which also stops a statement still running there.
    pub fn end_index_session(&self, connection_id: &str) {
        let tab = self.index_tab(connection_id);
        if SessionRole::parse(&tab) == SessionRole::Index {
            self.drop_session(connection_id, &tab);
        }
    }

    /// Nobody looks at `tab` any more, but it isn't closed (see
    /// [`OutputRegistry::leave_tab`]): its outputs may be freed for memory.
    /// Its sessions close when idle.
    pub fn leave_tab(&self, tab_id: &str) {
        self.outputs.leave_tab(tab_id);
        self.outputs_changed();
    }

    /// Record a flavor the server revealed on the connection (its `flavor`
    /// option, e.g. `redshift` behind a DNS alias): the AI policy and the
    /// form read it from the configuration (a Redshift read-only session
    /// isn't taken as enforced by the server).
    pub(crate) fn remember_flavor(&self, connection_id: &str, flavor: &str) {
        let ws = self.workspace();
        let Ok(mut p) = ws.get_connection(connection_id) else { return };
        if p.config.opt("flavor").is_some_and(|f| f.eq_ignore_ascii_case(flavor)) {
            return;
        }
        p.config.options.insert("flavor".into(), flavor.into());
        match ws.save_connection(p) {
            Ok(_) => tracing::info!(connection = connection_id, flavor, "server flavor recorded on the connection"),
            Err(e) => tracing::warn!(connection = connection_id, flavor, error = %e, "could not record the server's flavor"),
        }
    }

    /// Close the database sessions of a run key (keeps its outputs).
    pub fn release_sessions(&self, tab: &str) {
        self.drop_sessions(|(_, t), _| SessionRole::parse(t).belongs_to(tab));
    }
}

/// Manual commit opens a transaction before a write unless one is open.
/// `Unknown` from SQL Server and Snowflake suggests writes open one by
/// themselves (implicit transactions, autocommit off): no BEGIN, which
/// would nest on SQL Server (one COMMIT wouldn't end it), once the server
/// confirms it ([`implicit_transactions_on`]). From others, BEGIN anyway:
/// "already in a transaction" from the server is better than a write that
/// commits on its own in manual mode.
fn needs_begin(kind: databrain_connector_core::ConnectorKind, state: TxState) -> bool {
    use databrain_connector_core::ConnectorKind as K;
    match state {
        TxState::Open => false,
        TxState::Unknown => !matches!(kind, K::Mssql | K::Snowflake),
        TxState::None => true,
    }
}

/// The server says writes open a transaction by themselves on this session
/// (SQL Server `IMPLICIT_TRANSACTIONS` in `@@OPTIONS`, Snowflake's
/// `AUTOCOMMIT` parameter off). `false` when it can't be asked: then a
/// BEGIN is sent, which at worst fails as "already in a transaction".
async fn implicit_transactions_on(kind: databrain_connector_core::ConnectorKind, session: &dyn Session) -> bool {
    use databrain_connector_core::ConnectorKind as K;
    let sql = match kind {
        K::Mssql => "select cast(@@OPTIONS & 2 as int) as implicit",
        K::Snowflake => "show parameters like 'AUTOCOMMIT' in session",
        _ => return false,
    };
    let Ok((cols, rows)) = databrain_connector_core::query_table(session, Statement::internal(sql)).await else { return false };
    implicit_from(kind, &cols, &rows)
}

/// [`implicit_transactions_on`] from the server's answer.
fn implicit_from(kind: databrain_connector_core::ConnectorKind, cols: &[String], rows: &[Vec<Option<String>>]) -> bool {
    use databrain_connector_core::ConnectorKind as K;
    let col = if kind == K::Mssql { Some(0) } else { cols.iter().position(|c| c.eq_ignore_ascii_case("value")) };
    let value = col.and_then(|i| rows.first().and_then(|r| r.get(i).cloned().flatten())).unwrap_or_default();
    match kind {
        K::Mssql => value.trim().parse::<i64>().is_ok_and(|v| v != 0),
        _ => value.trim().eq_ignore_ascii_case("false"),
    }
}

/// `m` minutes; a huge setting means "practically never", not an overflow.
fn minutes(m: u64) -> Duration {
    Duration::from_secs(m.saturating_mul(60))
}

/// One connection attempt per session key at a time. The entry is removed
/// when the last caller using it is done, so the map doesn't keep one per
/// tab or job step ever opened.
struct ConnectGate<'a> {
    map: &'a Mutex<HashMap<SessionKey, Arc<tokio::sync::Mutex<()>>>>,
    key: SessionKey,
    gate: Arc<tokio::sync::Mutex<()>>,
}

impl<'a> ConnectGate<'a> {
    fn enter(map: &'a Mutex<HashMap<SessionKey, Arc<tokio::sync::Mutex<()>>>>, key: &SessionKey) -> Self {
        let gate = map.lock().entry(key.clone()).or_default().clone();
        Self { map, key: key.clone(), gate }
    }
}

impl Drop for ConnectGate<'_> {
    fn drop(&mut self) {
        let mut m = self.map.lock();
        // Clones are taken under this lock: 2 = the map's and ours, nobody waiting.
        if Arc::strong_count(&self.gate) == 2 && m.get(&self.key).is_some_and(|g| Arc::ptr_eq(g, &self.gate)) {
            m.remove(&self.key);
        }
    }
}

/// A session key held busy (see [`QueryEngine::claim`]); dropping it frees
/// the key, however the holder ends.
pub(crate) struct Claim<'a> {
    engine: &'a QueryEngine,
    id: String,
    kept: bool,
}

impl Claim<'_> {
    /// Keep the entry after this claim drops: a run's job ends it (its
    /// task removes the entry, see `JobGuard`).
    pub(crate) fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.engine.jobs.lock().remove(&self.id);
        }
    }
}

#[cfg(test)]
mod minutes_tests {
    use super::*;

    #[test]
    fn manual_commit_begins_unless_writes_open_a_transaction_themselves() {
        use databrain_connector_core::ConnectorKind::*;
        assert!(needs_begin(Mssql, TxState::None) && needs_begin(Postgres, TxState::None));
        assert!(!needs_begin(Mssql, TxState::Open) && !needs_begin(Postgres, TxState::Open));
        // Implicit transactions: the write opens one; BEGIN would nest.
        assert!(!needs_begin(Mssql, TxState::Unknown) && !needs_begin(Snowflake, TxState::Unknown));
        // A connector that can't tell: BEGIN anyway.
        assert!(needs_begin(Sqlite, TxState::Unknown) && needs_begin(Oracle, TxState::Unknown));
    }

    /// BEGIN is skipped only when the server says writes open a
    /// transaction by themselves; an answer it can't read means BEGIN.
    #[test]
    fn the_server_confirms_implicit_transactions() {
        use databrain_connector_core::ConnectorKind::*;
        let row = |v: &str| vec![vec![Some(v.to_string())]];
        assert!(implicit_from(Mssql, &["implicit".into()], &row("2")));
        assert!(!implicit_from(Mssql, &["implicit".into()], &row("0")), "off: BEGIN");
        assert!(!implicit_from(Mssql, &["implicit".into()], &[]));
        let cols: Vec<String> = ["key", "value", "default", "level"].map(String::from).into();
        let sf = |v: &str| vec![vec![Some("AUTOCOMMIT".into()), Some(v.into()), Some("true".into()), Some("SESSION".into())]];
        assert!(implicit_from(Snowflake, &cols, &sf("false")));
        assert!(!implicit_from(Snowflake, &cols, &sf("true")), "autocommit on: BEGIN");
        assert!(!implicit_from(Snowflake, &["key".into()], &row("AUTOCOMMIT")), "no value column");
    }

    #[test]
    fn huge_idle_minutes_dont_overflow() {
        assert_eq!(minutes(2), Duration::from_secs(120));
        assert_eq!(minutes(u64::MAX), Duration::from_secs(u64::MAX));
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[tokio::test]
    async fn gates_are_removed_when_done() {
        let map = Mutex::new(HashMap::new());
        let key: SessionKey = ("c".into(), "t".into());
        {
            let a = ConnectGate::enter(&map, &key);
            let held = a.gate.lock().await;
            let b = ConnectGate::enter(&map, &key);
            assert!(Arc::ptr_eq(&a.gate, &b.gate), "one gate per key");
            drop(held);
            drop(a);
            assert_eq!(map.lock().len(), 1, "kept while another caller uses it");
            drop(b);
        }
        assert!(map.lock().is_empty());
    }
}

/// The query that reads a session's id on its server (§4.2 of the trace
/// design), where the database has one that Server details can match.
pub(crate) fn session_id_sql(kind: databrain_connector_core::ConnectorKind) -> Option<&'static str> {
    use databrain_connector_core::ConnectorKind as K;
    match kind {
        // PostgreSQL and Redshift: the backend's pid.
        K::Postgres => Some("SELECT pg_backend_pid()"),
        // MySQL and MariaDB: the thread id performance_schema keys on.
        K::Mysql => Some("SELECT CONNECTION_ID()"),
        K::Mssql => Some("SELECT @@SPID"),
        K::Oracle => Some("SELECT SYS_CONTEXT('USERENV', 'SID') FROM dual"),
        // Tests read one on SQLite, which has none.
        #[cfg(test)]
        K::Sqlite => Some("SELECT 4242"),
        _ => None,
    }
}
