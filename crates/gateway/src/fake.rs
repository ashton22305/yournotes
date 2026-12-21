//! The database in memory, for this crate's tests.

#[cfg(test)]
pub(crate) mod db {
    use crate::store::{Endpoint, Store, StoreTx};
    use std::sync::{Arc, Mutex, MutexGuard};
    use time::OffsetDateTime;
    use uuid::Uuid;
    use yn_core::caller::Caller;
    use yn_core::error::{Error, Result};

    /// The tables, as far as the gateway sees them.
    #[derive(Clone, Default)]
    pub struct Tables {
        /// Session token and account.
        pub sessions: Vec<(String, Uuid)>,
        /// Lease, account and the model the job was queued with.
        pub leases: Vec<(String, Uuid, Option<Uuid>)>,
        pub admins: Vec<Uuid>,
        pub endpoints: Vec<Endpoint>,
        pub choices: Vec<(Uuid, String, Option<Uuid>)>,
        pub grants: Vec<(Option<Uuid>, String, i32)>,
        /// Set to say a limit is reached: before the call, or only when reserving.
        pub free_at: Option<OffsetDateTime>,
        pub refuse_reserving_until: Option<OffsetDateTime>,
        pub reserve_without_record: bool,
        pub reserved: Vec<(Uuid, i32)>,
        pub settled: Vec<(Uuid, i32)>,
        /// The limits every usage question was asked with.
        pub limits_asked: Vec<(i64, i64)>,
    }

    #[derive(Clone, Default)]
    pub struct FakeStore(Arc<Mutex<Tables>>);

    impl FakeStore {
        pub fn tables(&self) -> MutexGuard<'_, Tables> {
            self.0.lock().unwrap()
        }
    }

    /// Writes stay in the draft until committed.
    pub struct FakeTx {
        store: FakeStore,
        draft: Tables,
        caller: Caller,
    }

    impl FakeTx {
        fn me(&self) -> Option<Uuid> {
            match &self.caller {
                Caller::Session(token) => self.draft.sessions.iter().find(|s| s.0 == *token).map(|s| s.1),
                Caller::Lease(lease) => self.draft.leases.iter().find(|l| l.0 == *lease).map(|l| l.1),
            }
        }

        fn visible(&self) -> impl Iterator<Item = &Endpoint> {
            let me = self.me();
            self.draft.endpoints.iter().filter(move |e| me.is_some() && (e.account_id.is_none() || e.account_id == me))
        }

        fn first(&self, wanted: impl Fn(&Endpoint) -> bool) -> Option<Endpoint> {
            self.visible().find(|e| wanted(e)).cloned()
        }
    }

    impl Store for FakeStore {
        type Tx = FakeTx;

        async fn begin(&self, caller: &Caller) -> Result<FakeTx> {
            Ok(FakeTx { store: self.clone(), draft: self.tables().clone(), caller: caller.clone() })
        }

        async fn settle_usage(&self, reservation: Uuid, tokens: i32) -> Result<()> {
            self.tables().settled.push((reservation, tokens));
            Ok(())
        }
    }

    impl StoreTx for FakeTx {
        async fn current_account(&mut self) -> Result<Option<Uuid>> {
            Ok(self.me())
        }

        async fn is_recent_admin(&mut self) -> Result<bool> {
            Ok(self.me().is_some_and(|me| self.draft.admins.contains(&me)))
        }

        async fn endpoints(&mut self) -> Result<Vec<Endpoint>> {
            Ok(self.visible().cloned().collect())
        }

        async fn endpoint(&mut self, id: Uuid) -> Result<Endpoint> {
            self.first(|e| e.id == id).ok_or_else(Error::not_found)
        }

        async fn own_endpoint(&mut self, id: Uuid, owner: Uuid) -> Result<Option<Endpoint>> {
            Ok(self.first(|e| e.id == id && e.account_id == Some(owner)))
        }

        async fn shared_endpoint(&mut self) -> Result<Option<Endpoint>> {
            Ok(self.first(|e| e.account_id.is_none()))
        }

        async fn chosen_endpoint(&mut self, choice: &str, id: Option<Uuid>) -> Result<Option<Endpoint>> {
            Ok(self.first(|e| if choice == "shared" { e.account_id.is_none() } else { Some(e.id) == id }))
        }

        async fn pinned_endpoint(&mut self) -> Result<Option<Endpoint>> {
            let Caller::Lease(lease) = &self.caller else { return Ok(None) };
            let pinned = self.draft.leases.iter().find(|l| l.0 == *lease).and_then(|l| l.2);
            Ok(self.first(|e| Some(e.id) == pinned))
        }

        async fn own_endpoint_count(&mut self, owner: Uuid) -> Result<i64> {
            Ok(self.visible().filter(|e| e.account_id == Some(owner)).count() as i64)
        }

        async fn model_choice(&mut self, account: Uuid) -> Result<(String, Option<Uuid>)> {
            let chosen = self.draft.choices.iter().find(|c| c.0 == account);
            Ok(chosen.map_or(("none".to_owned(), None), |c| (c.1.clone(), c.2)))
        }

        async fn set_model_choice(&mut self, account: Uuid, choice: &str, endpoint: Option<Uuid>) -> Result<()> {
            self.draft.choices.retain(|c| c.0 != account);
            self.draft.choices.push((account, choice.to_owned(), endpoint));
            Ok(())
        }

        async fn has_private_grant(&mut self, owner: Option<Uuid>, host: &str, port: i32) -> Result<bool> {
            Ok(self.draft.grants.iter().any(|g| g.0 == owner && g.1 == host && g.2 == port))
        }

        async fn insert_endpoint(&mut self, row: &Endpoint) -> Result<u64> {
            self.draft.endpoints.push(Endpoint { revision: 1, ..row.clone() });
            Ok(1)
        }

        async fn update_endpoint(&mut self, row: &Endpoint) -> Result<u64> {
            let same =
                |e: &&mut Endpoint| e.id == row.id && e.account_id == row.account_id && e.revision == row.revision;
            let Some(old) = self.draft.endpoints.iter_mut().find(same) else { return Ok(0) };
            *old = Endpoint { revision: row.revision + 1, ..row.clone() };
            Ok(1)
        }

        async fn delete_endpoint(&mut self, id: Uuid, owner: Uuid) -> Result<u64> {
            let before = self.draft.endpoints.len();
            self.draft.endpoints.retain(|e| !(e.id == id && e.account_id == Some(owner)));
            Ok((before - self.draft.endpoints.len()) as u64)
        }

        async fn usage_free_at(&mut self, per_5h: i64, per_day: i64) -> Result<Option<OffsetDateTime>> {
            self.store.tables().limits_asked.push((per_5h, per_day));
            Ok(self.draft.free_at)
        }

        async fn reserve_usage(
            &mut self,
            tokens: i32,
            per_5h: i64,
            per_day: i64,
        ) -> Result<(Option<Uuid>, Option<OffsetDateTime>)> {
            self.store.tables().limits_asked.push((per_5h, per_day));
            let id = Uuid::new_v4();
            self.draft.reserved.push((id, tokens));
            let record = (!self.draft.reserve_without_record).then_some(id);
            let until = self.draft.refuse_reserving_until;
            Ok((record.filter(|_| until.is_none()), until))
        }

        async fn commit(self) -> Result<()> {
            let mut tables = self.store.tables();
            let limits_asked = std::mem::take(&mut tables.limits_asked);
            let settled = std::mem::take(&mut tables.settled);
            *tables = Tables { limits_asked, settled, ..self.draft };
            Ok(())
        }
    }
}
