// © 2026 aiaiaiai · aiaiaiai.org
// SPDX-License-Identifier: MPL-2.0

// xPing's engine (migrations/0028_xping_engines.sql): stored as Core's
// `XpingEngine`, read and replaced in one write transaction so two devices
// forcing at once cannot both spend from the same energy.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XpingSeedsRepairRefusal {
    IonEquipped,
    SessionChanged,
    StaleEngine,
    InsufficientSeeds,
    Engine(nilxone_contracts::XpingEngineError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IonGrant {
    Granted,
    AlreadyOwned,
    OrderBoundElsewhere,
    SecondPayment,
    Revoked,
    Refused,
}

fn ion_engine(now_ms: u64) -> nilxone_contracts::XpingEngine {
    nilxone_contracts::XpingEngine::new(now_ms)
}

impl IdentityRepository {
    /// Internal settlement adapter only. The host authenticates Market and
    /// verifies the settled receipt. Bind it again to the active buyer here.
    pub async fn grant_xping_ion(
        &self,
        owner: &PubDress,
        active_session_hash: &[u8],
        now_ms: u64,
        order: &str,
        buyer: &[u8],
        digester: &crate::SecretDigester,
    ) -> Result<IonGrant, RepositoryError> {
        if order.is_empty() || order.len() > 128 || !order.bytes().all(|b| b.is_ascii_graphic()) {
            return Ok(IonGrant::Refused);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !spend_actor_session_active_in(&mut tx, owner, active_session_hash, now_ms / 1000).await? {
            return Ok(IonGrant::Refused);
        }
        let Some(subject): Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT s.subject FROM identity_subjects s JOIN identities i USING (pub_dress)
             WHERE s.pub_dress = ? AND i.identity_kind = 'human'",
        ).bind(owner.as_str()).fetch_optional(&mut *tx).await? else { return Ok(IonGrant::Refused); };
        let hex: String = subject.iter().map(|byte| format!("{byte:02x}")).collect();
        if digester.digest("market-pairwise-subject-v1", &hex).as_slice() != buyer {
            return Ok(IonGrant::Refused);
        }
        let timestamp = i64::try_from(now_ms).map_err(|_| RepositoryError::CorruptPubInfo)?;
        let inserted = sqlx::query(
            "INSERT INTO xping_ion (subject, market_order, granted_at_ms)
             VALUES (?, ?, ?) ON CONFLICT DO NOTHING",
        ).bind(&subject).bind(order).bind(timestamp).execute(&mut *tx).await?;
        let result = if inserted.rows_affected() == 1 {
            IonGrant::Granted
        } else {
            let existing: Option<(Vec<u8>, Option<i64>)> = sqlx::query_as(
                "SELECT subject, revoked_at_ms FROM xping_ion WHERE market_order = ?",
            ).bind(order).fetch_optional(&mut *tx).await?;
            match existing {
                None => IonGrant::SecondPayment,
                Some((other, _)) if other != subject => IonGrant::OrderBoundElsewhere,
                Some((_, Some(_))) => IonGrant::Revoked,
                Some((_, None)) => IonGrant::AlreadyOwned,
            }
        };
        tx.commit().await?;
        Ok(result)
    }

    pub async fn equip_xping_ion(
        &self,
        owner: &PubDress,
        active_session_hash: &[u8],
        now_ms: u64,
        equipped: bool,
    ) -> Result<bool, RepositoryError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !spend_actor_session_active_in(&mut tx, owner, active_session_hash, now_ms / 1000).await? {
            return Ok(false);
        }
        let updated = sqlx::query(
            "UPDATE xping_ion SET equipped = ?
             WHERE revoked_at_ms IS NULL AND subject = (SELECT subject FROM identity_subjects WHERE pub_dress = ?)",
        ).bind(equipped).bind(owner.as_str()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(updated.rows_affected() == 1)
    }

    /// None = unowned. A stored false means the original engine is selected.
    pub async fn xping_loadout(
        &self, owner: &PubDress, now_ms: u64,
    ) -> Result<(nilxone_contracts::XpingEngine, Option<bool>), RepositoryError> {
        let mut tx = self.pool.begin().await?;
        let ion = xping_ion_in(&mut tx, owner).await?;
        let engine = if ion == Some(true) {
            ion_engine(now_ms)
        } else {
            read_xping_engine_in(&mut tx, owner, now_ms).await?
        };
        tx.commit().await?;
        Ok((engine, ion))
    }

    #[cfg(test)]
    /// Test-only: this Bond's starter credit was issued earlier (and spent),
    /// so a fixture's balance is exactly what the test funded.
    pub(crate) async fn mark_starter_seeds_issued_for_test(&self, owner: &str) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO bond_seed_credits \
             (owner_pub_dress, source_kind, source_id, amount_minor, committed_at_ms) \
             VALUES (?, 'starter', 'once', 10000, 0)",
        )
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

impl IdentityRepository {
    /// Repairs xPing and debits the Identity-owned seeds wallet in one
    /// transaction. Local inventory is never payment evidence.
    pub async fn repair_xping_with_seeds(
        &self,
        owner: &PubDress,
        active_session_hash: &[u8],
        expected: nilxone_contracts::XpingEngine,
        now_ms: u64,
    ) -> Result<Result<nilxone_contracts::XpingEngine, XpingSeedsRepairRefusal>, RepositoryError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !spend_actor_session_active_in(&mut tx, owner, active_session_hash, now_ms / 1000).await? {
            return Ok(Err(XpingSeedsRepairRefusal::SessionChanged));
        }
        if xping_ion_in(&mut tx, owner).await? == Some(true) {
            return Ok(Err(XpingSeedsRepairRefusal::IonEquipped));
        }
        credit_starter_seeds_in(&mut tx, owner, now_ms).await?;

        let current = read_xping_engine_in(&mut tx, owner, now_ms).await?;
        if current != expected {
            return Ok(Err(XpingSeedsRepairRefusal::StaleEngine));
        }
        let price = current.repair_seeds(now_ms);
        let next = match current.repaired(price, now_ms) {
            Ok(next) => next,
            Err(error) => return Ok(Err(XpingSeedsRepairRefusal::Engine(error))),
        };
        let amount = i64::try_from(price).map_err(|_| RepositoryError::CorruptSeedsBalance)?;
        let spent = sqlx::query(
            "UPDATE bond_seeds SET balance = balance - ? \
             WHERE owner_pub_dress = ? AND balance >= ?",
        )
        .bind(amount)
        .bind(owner.as_str())
        .bind(amount)
        .execute(&mut *tx)
        .await?;
        if spent.rows_affected() != 1 {
            return Ok(Err(XpingSeedsRepairRefusal::InsufficientSeeds));
        }

        let to_i64 = |value: u64| i64::try_from(value).map_err(|_| RepositoryError::CorruptPubInfo);
        sqlx::query(
            "INSERT INTO xping_engines \
             (owner_pub_dress, energy_permille, at_ms, empty_forced_ms, broken_at_ms) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT(owner_pub_dress) DO UPDATE SET \
             energy_permille = excluded.energy_permille, at_ms = excluded.at_ms, \
             empty_forced_ms = excluded.empty_forced_ms, broken_at_ms = excluded.broken_at_ms",
        )
        .bind(owner.as_str())
        .bind(i64::from(next.energy_permille))
        .bind(to_i64(next.at_ms.get())?)
        .bind(to_i64(next.empty_forced_ms.get())?)
        .bind(next.broken_at_ms.map(|at| to_i64(at.get())).transpose()?)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok(next))
    }

    /// Applies `change` to the Bond's engine at `now_ms` and stores the
    /// answer. A Bond with no stored engine starts from a full one. A refused
    /// change stores nothing and is answered as it was refused.
    pub async fn change_xping_engine<E>(
        &self,
        owner: &PubDress,
        now_ms: u64,
        change: impl FnOnce(nilxone_contracts::XpingEngine) -> Result<nilxone_contracts::XpingEngine, E>,
    ) -> Result<Result<nilxone_contracts::XpingEngine, E>, RepositoryError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if xping_ion_in(&mut transaction, owner).await? == Some(true) {
            return Ok(Ok(ion_engine(now_ms)));
        }
        let current = read_xping_engine_in(&mut transaction, owner, now_ms).await?;
        let next = match change(current) {
            Ok(next) => next,
            Err(refused) => return Ok(Err(refused)),
        };
        let to_i64 = |value: u64| i64::try_from(value).map_err(|_| RepositoryError::CorruptPubInfo);
        sqlx::query(
            "INSERT INTO xping_engines \
             (owner_pub_dress, energy_permille, at_ms, empty_forced_ms, broken_at_ms) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT(owner_pub_dress) DO UPDATE SET \
             energy_permille = excluded.energy_permille, at_ms = excluded.at_ms, \
             empty_forced_ms = excluded.empty_forced_ms, broken_at_ms = excluded.broken_at_ms",
        )
        .bind(owner.as_str())
        .bind(i64::from(next.energy_permille))
        .bind(to_i64(next.at_ms.get())?)
        .bind(to_i64(next.empty_forced_ms.get())?)
        .bind(next.broken_at_ms.map(|at| to_i64(at.get())).transpose()?)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(Ok(next))
    }

    /// The Bond's engine, or a full one at `now_ms` when none is stored.
    pub async fn read_xping_engine(
        &self,
        owner: &PubDress,
        now_ms: u64,
    ) -> Result<nilxone_contracts::XpingEngine, RepositoryError> {
        Ok(self.xping_loadout(owner, now_ms).await?.0)
    }
}

async fn xping_ion_in(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &PubDress,
) -> Result<Option<bool>, RepositoryError> {
    Ok(sqlx::query_scalar(
        "SELECT equipped FROM xping_ion JOIN identity_subjects USING (subject) WHERE pub_dress = ? AND revoked_at_ms IS NULL",
    ).bind(owner.as_str()).fetch_optional(&mut **tx).await?)
}

async fn read_xping_engine_in(
    transaction: &mut Transaction<'_, Sqlite>,
    owner: &PubDress,
    now_ms: u64,
) -> Result<nilxone_contracts::XpingEngine, RepositoryError> {
    let row = sqlx::query_as::<_, (i64, i64, i64, Option<i64>)>(
        "SELECT energy_permille, at_ms, empty_forced_ms, broken_at_ms \
         FROM xping_engines WHERE owner_pub_dress = ?",
    )
    .bind(owner.as_str())
    .fetch_optional(&mut **transaction)
    .await?;
    let Some((energy, at_ms, empty_forced_ms, broken_at_ms)) = row else {
        return Ok(nilxone_contracts::XpingEngine::new(now_ms));
    };
    let to_u64 = |value: i64| u64::try_from(value).map_err(|_| RepositoryError::CorruptPubInfo);
    Ok(nilxone_contracts::XpingEngine {
        energy_permille: u16::try_from(energy)
            .ok()
            .filter(|energy| *energy <= nilxone_contracts::XPING_FULL_ENERGY)
            .ok_or(RepositoryError::CorruptPubInfo)?,
        at_ms: DecimalU64::new(to_u64(at_ms)?),
        empty_forced_ms: DecimalU64::new(to_u64(empty_forced_ms)?),
        broken_at_ms: broken_at_ms
            .map(|at| to_u64(at).map(DecimalU64::new))
            .transpose()?,
    })
}

#[cfg(test)]
mod product_session_tests {
    use super::{IonGrant, XpingSeedsRepairRefusal};
    use crate::{ProviderIdentity, PubDress};

    #[tokio::test]
    async fn ion_is_buyer_bound_and_preserves_the_stored_engine() {
        let (repo, _dir) = super::product_session_testing::file_repository().await;
        let sky: PubDress = "0x1sky".parse().unwrap();
        repo.register(&sky, &ProviderIdentity::telegram(7), 100).await.unwrap();
        super::product_session_testing::attach(&repo, "0x1sky", true).await;
        let session = &super::product_session_testing::TOKEN;
        let now = 5_000_000;
        let key = crate::NativeAuthConfig::new([1u8; 64], [2u8; 64]).unwrap().secret_digester();
        let buyer = repo.market_pairwise_subject(sky.as_str(), &key).await.unwrap();
        let original = repo.change_xping_engine(&sky, now, |engine| engine.force(10_000, now))
            .await.unwrap().unwrap();
        assert!(!repo.equip_xping_ion(&sky, session, now, true).await.unwrap());
        assert_eq!(repo.grant_xping_ion(&sky, session, now, "o1", &[0; 32], &key).await.unwrap(), IonGrant::Refused);
        assert_eq!(repo.grant_xping_ion(&sky, session, now, "o1", &buyer, &key).await.unwrap(), IonGrant::Granted);
        let full = nilxone_contracts::XpingEngine::new(now);
        assert_eq!(repo.xping_loadout(&sky, now).await.unwrap(), (full, Some(true)));
        assert_eq!(repo.change_xping_engine(&sky, now, |engine| engine.force(60_000, now))
            .await.unwrap().unwrap(), full);
        assert!(matches!(repo.repair_xping_with_seeds(&sky, session, original, now).await.unwrap(),
            Err(XpingSeedsRepairRefusal::IonEquipped)));
        assert!(repo.equip_xping_ion(&sky, session, now, false).await.unwrap());
        assert_eq!(repo.grant_xping_ion(&sky, session, now, "o1", &buyer, &key).await.unwrap(), IonGrant::AlreadyOwned);
        assert_eq!(repo.grant_xping_ion(&sky, session, now, "o2", &buyer, &key).await.unwrap(), IonGrant::SecondPayment);
        assert_eq!(repo.xping_loadout(&sky, now).await.unwrap(), (original, Some(false)));
        let renamed: PubDress = "0x1sky2".parse().unwrap();
        repo.rename_pub_dress(&sky, &renamed).await.unwrap();
        assert_eq!(repo.xping_loadout(&renamed, now).await.unwrap().1, Some(false));
        sqlx::query("UPDATE xping_ion SET revoked_at_ms = granted_at_ms WHERE market_order = 'o1'")
            .execute(&repo.pool).await.unwrap();
        assert_eq!(repo.xping_loadout(&renamed, now).await.unwrap().1, None);
    }

    #[tokio::test]
    async fn only_the_active_attached_product_session_may_repair() {
        for (active, bound) in [(true, true), (false, true), (true, false)] {
            let (repository, _dir) = super::product_session_testing::file_repository().await;
            let sky: PubDress = "0x1sky".parse().expect("owner");
            repository
                .register(&sky, &ProviderIdentity::telegram(7), 100)
                .await
                .expect("registration");
            super::product_session_testing::attach(&repository, "0x1sky", active).await;
            if !bound {
                sqlx::query("DELETE FROM legacy_bond_bindings")
                    .execute(&repository.pool)
                    .await
                    .unwrap();
            }
            let engine = repository.read_xping_engine(&sky, 5_000_000).await.unwrap();
            let outcome = repository
                .repair_xping_with_seeds(&sky, &super::product_session_testing::TOKEN, engine, 5_000_000)
                .await
                .unwrap();
            let refused = matches!(outcome, Err(XpingSeedsRepairRefusal::SessionChanged));
            assert_eq!(refused, !(active && bound), "active={active} bound={bound}: {outcome:?}");
        }
    }
}
