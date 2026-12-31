#![forbid(unsafe_code)]

//! Product authority for first-party shared-auth sign-ins.
//!
//! An ordinary shared-auth login proves *who* someone is. It carries no product
//! scopes and no organisation. In this mode the API decides both from its own
//! membership records on every request, so removing a member takes effect at
//! once and nothing in the token can name a tenant.

use uuid::Uuid;

use super::guards::{
    SCOPE_ORGS_READ, SCOPE_ORGS_WRITE, SCOPE_PLANS_WRITE, SCOPE_RUNS_READ, SCOPE_RUNS_WRITE,
    SCOPE_WORKERS_READ, SCOPE_WORKERS_WRITE,
};
use super::{AuthSource, VerifiedActor};
use crate::domain::orgs::OrgRole;
use crate::store::Store;

/// Shared-auth reserves this subject prefix for machine credentials.
const WORKLOAD_PREFIX: &str = "workload:";

/// Scopes implied by a role. `sync:rw`, `embeddings:*` and `chat:internal` are
/// never implied: the sync log is not tenant-scoped.
#[must_use]
pub const fn scopes_for(role: Option<OrgRole>) -> &'static [&'static str] {
    match role {
        // Enough to create a first organisation, nothing else.
        None => &[SCOPE_ORGS_READ, SCOPE_ORGS_WRITE],
        Some(OrgRole::Billing) => &[SCOPE_ORGS_READ, SCOPE_ORGS_WRITE, SCOPE_RUNS_READ],
        Some(OrgRole::Member) => &[
            SCOPE_ORGS_READ,
            SCOPE_ORGS_WRITE,
            SCOPE_RUNS_READ,
            SCOPE_RUNS_WRITE,
            SCOPE_WORKERS_READ,
            SCOPE_PLANS_WRITE,
        ],
        Some(OrgRole::Owner | OrgRole::Admin) => &[
            SCOPE_ORGS_READ,
            SCOPE_ORGS_WRITE,
            SCOPE_RUNS_READ,
            SCOPE_RUNS_WRITE,
            SCOPE_WORKERS_READ,
            SCOPE_WORKERS_WRITE,
            SCOPE_PLANS_WRITE,
        ],
    }
}

/// Replace the token's tenant with the caller's stored membership.
///
/// A token that already carries scopes was delegated for something specific and
/// is returned unwidened, as are workload and non-shared-auth tokens.
pub async fn resolve(store: &Store, mut actor: VerifiedActor) -> VerifiedActor {
    if actor.source != AuthSource::SharedAuth
        || !actor.scopes.is_empty()
        || actor.subject.starts_with(WORKLOAD_PREFIX)
    {
        return actor;
    }
    let membership: Option<(Uuid, OrgRole)> = match store.user_by_subject(&actor.subject).await {
        Some(user) => store.primary_membership(user.id).await,
        None => None,
    };
    actor.org_id = membership.map(|(org_id, _)| org_id);
    actor.scopes = scopes_for(membership.map(|(_, role)| role))
        .iter()
        .map(|scope| (*scope).to_owned())
        .collect();
    actor
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::domain::orgs::{NewOrg, Org, OrgMember};
    use crate::domain::users::User;

    const AT: &str = "2026-01-01T00:00:00Z";

    fn token(subject: &str) -> VerifiedActor {
        VerifiedActor {
            subject: subject.to_owned(),
            // What a hostile or merely unrelated tenant claim would look like.
            org_id: Some(Uuid::from_u128(99)),
            roles: BTreeSet::new(),
            scopes: BTreeSet::new(),
            source: AuthSource::SharedAuth,
            email: None,
        }
    }

    async fn store_with(role: OrgRole) -> (Store, Uuid) {
        let store = Store::new(60_000, 16);
        let user = User::create(Uuid::from_u128(1), "sub-1".to_owned(), None, AT.to_owned())
            .expect("valid user");
        let org = Org::create(
            Uuid::from_u128(2),
            NewOrg {
                slug: "acme".to_owned(),
                name: "Acme".to_owned(),
                verified_domain: None,
            },
            AT.to_owned(),
        )
        .expect("valid org");
        let org_id = org.id;
        let member = OrgMember {
            org_id,
            user_id: user.id,
            role,
            joined_at: AT.to_owned(),
        };
        store.insert_user(user).await;
        store.insert_org(org, member).await;
        (store, org_id)
    }

    #[tokio::test]
    async fn the_tenant_comes_from_membership_and_never_from_the_token() {
        let (store, org_id) = store_with(OrgRole::Owner).await;
        let actor = resolve(&store, token("sub-1")).await;
        assert_eq!(actor.org_id, Some(org_id));
        assert!(actor.has_scope(SCOPE_WORKERS_WRITE));

        let stranger = resolve(&store, token("sub-2")).await;
        assert_eq!(stranger.org_id, None);
        assert!(!stranger.has_scope(SCOPE_RUNS_READ));
        assert!(stranger.has_scope(SCOPE_ORGS_WRITE));
    }

    #[tokio::test]
    async fn a_role_limits_what_a_member_may_do() {
        let (store, _) = store_with(OrgRole::Billing).await;
        let actor = resolve(&store, token("sub-1")).await;
        assert!(actor.has_scope(SCOPE_RUNS_READ));
        assert!(!actor.has_scope(SCOPE_RUNS_WRITE));
        assert!(!scopes_for(Some(OrgRole::Member)).contains(&SCOPE_WORKERS_WRITE));
    }

    #[tokio::test]
    async fn delegated_and_workload_tokens_are_never_widened() {
        let (store, _) = store_with(OrgRole::Owner).await;
        let mut delegated = token("sub-1");
        delegated.scopes.insert(SCOPE_RUNS_READ.to_owned());
        assert_eq!(resolve(&store, delegated.clone()).await, delegated);

        let workload = token("workload:ci");
        assert_eq!(resolve(&store, workload.clone()).await, workload);
    }
}
