//! Who may do what in a vault, role by role, against a real database. Written
//! against the behaviour before `authz::authorize` existed and kept as the
//! guard that routing every check through it changed nothing.

mod common;

use eunomia_backend::pool::{ControlDb, OrgDb};
use eunomia_backend::entities::service as entities;
use eunomia_backend::error::AppResult;
use eunomia_backend::models_user::User;
use eunomia_backend::ontology::{self, metric, property};
use eunomia_backend::vaults::service as vaults;
use eunomia_backend::rid;
use surrealdb::types::RecordId;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Who {
    Owner,
    Member,
    Contributor,
    Viewer,
    Pending,
    Outsider,
}
use Who::*;

const WHOS: [Who; 6] = [Owner, Member, Contributor, Viewer, Pending, Outsider];

struct World {
    db: OrgDb,
    org: eunomia_backend::state::OrgState,
    control: ControlDb,
    owner: User,
    member: User,
    contributor: User,
    viewer: User,
    pending: User,
    outsider: User,
    spare: User,
}

impl World {
    fn user(&self, who: Who) -> &User {
        match who {
            Owner => &self.owner,
            Member => &self.member,
            Contributor => &self.contributor,
            Viewer => &self.viewer,
            Pending => &self.pending,
            Outsider => &self.outsider,
        }
    }

    /// A fresh org vault owned by `owner`, with `member`, `contributor` and `viewer` active and `pending` invited.
    async fn vault(&self) -> RecordId {
        let v = common::sys(vaults::create_vault(&self.db, &self.control, &self.owner.id, &format!("Team {}", uuid::Uuid::new_v4().simple()), "org")).await.unwrap();
        let v: RecordId = rid::parse(&v.id).unwrap();
        for (u, role, accept) in [(&self.member, "member", true), (&self.contributor, "contributor", true), (&self.viewer, "viewer", true), (&self.pending, "member", false)] {
            common::sys(vaults::invite_member(&self.db, &self.control, &self.owner.id, &v, &u.email, role)).await.unwrap();
            if accept {
                common::sys(vaults::accept_invitation(&self.db, &self.control, &u.id, &v)).await.unwrap();
            }
        }
        v
    }
}

/// A `price` (money) on `product`.
fn price() -> ontology::Proposals {
    serde_json::from_value(serde_json::json!({"properties": [{"kind": "product", "name": "price", "datatype": "money", "unit": "AUD"}]})).unwrap()
}

/// `price` with an `avg_price` metric over it.
fn avg_price() -> ontology::Proposals {
    serde_json::from_value(serde_json::json!({
        "properties": [{"kind": "product", "name": "price", "datatype": "money", "unit": "AUD"}],
        "metrics": [{"kind": "product", "name": "avg_price", "expr": {"agg": "avg", "property": "price"}}],
    }))
    .unwrap()
}

async fn world() -> World {
    let state = common::bare_state().await;
    let mut users = Vec::new();
    for name in ["owner", "member", "contributor", "viewer", "pending", "outsider", "spare"] {
        users.push(common::register(&state, &format!("{name}@example.com")).await);
    }
    let db = common::org_db(&state, &users[0]).await;
    let org = state.org(&users[0].org).await.unwrap();
    let mut it = users.into_iter();
    World {
        db,
        org,
        control: state.control.clone(),
        owner: it.next().unwrap(),
        member: it.next().unwrap(),
        contributor: it.next().unwrap(),
        viewer: it.next().unwrap(),
        pending: it.next().unwrap(),
        outsider: it.next().unwrap(),
        spare: it.next().unwrap(),
    }
}

fn allowed<T>(r: AppResult<T>) -> bool {
    match r {
        Ok(_) => true,
        Err(e) => {
            assert_eq!(e.status, axum::http::StatusCode::FORBIDDEN, "denial must be a 403, got {e:?}");
            false
        }
    }
}

type Row = (&'static str, [bool; 6]);

/// Whether a row-level write changed anything. Only a viewer or contributor may be refused outright (403): everyone
/// else either changes the row or, as a non-member, finds no row.
fn changed(who: Who, r: AppResult<bool>) -> bool {
    match r {
        Ok(did) => did,
        Err(e) => {
            assert!(matches!(who, Viewer | Contributor) && e.status == axum::http::StatusCode::FORBIDDEN, "unexpected refusal for {who:?}: {e:?}");
            false
        }
    }
}

fn check(op: &str, who: Who, got: bool, want: bool) {
    assert_eq!(got, want, "{op} as {who:?}: expected allowed={want}");
}

#[tokio::test]
async fn vault_operations_matrix() {
    common::sys(Box::pin(async {
    let w = world().await;
    // [owner, member, contributor, viewer, pending, outsider]
    let rows: Vec<Row> = vec![
        ("read memories", [true, true, true, true, false, false]),
        ("write memories", [true, true, false, false, false, false]),
        ("upload a document", [true, true, true, false, false, false]),
        ("list members", [true, true, true, true, false, false]),
        ("rename", [true, false, false, false, false, false]),
        ("invite", [true, false, false, false, false, false]),
        ("remove member", [true, false, false, false, false, false]),
        ("delete", [true, false, false, false, false, false]),
        ("clone", [true, true, false, false, false, false]),
        ("merge", [true, true, false, false, false, false]),
        ("propose a property", [true, true, false, false, false, false]),
        ("decide a property", [true, false, false, false, false, false]),
        ("decide a metric", [true, false, false, false, false, false]),
        ("run a metric", [true, true, true, true, false, false]),
        ("auto-map records", [true, true, false, false, false, false]),
    ];
    for (op, want) in rows {
        for (i, who) in WHOS.into_iter().enumerate() {
            let v = w.vault().await;
            let u = w.user(who);
            let got = match op {
                "read memories" => allowed(entities::list_entities(&w.db, &u.id, None, Some(&v), None, 0).await),
                "write memories" => allowed(entities::upsert_entity(&w.db, &u.id, "person", "Bob", None, Some(&v)).await),
                "upload a document" => {
                    let up = eunomia_backend::documents::Upload { filename: "n.txt".into(), media_type: Some("text/plain".into()), bytes: b"notes".to_vec(), replace: None, vault: Some(rid::RecordIdExt::to_string(&v)) };
                    allowed(eunomia_backend::documents::upload(&w.org, &u.id, up).await)
                }
                "list members" => allowed(common::sys(vaults::list_members(&w.db, &w.control, &u.id, &v)).await),
                "rename" => allowed(common::sys(vaults::rename_vault(&w.db, &w.control, &u.id, &v, "Renamed")).await),
                "invite" => allowed(common::sys(vaults::invite_member(&w.db, &w.control, &u.id, &v, &w.spare.email, "member")).await),
                "remove member" => allowed(common::sys(vaults::remove_member(&w.db, &w.control, &u.id, &v, &w.pending.email)).await),
                "delete" => allowed(common::sys(vaults::delete_vault(&w.db, &w.control, &u.id, &v)).await),
                "clone" => allowed(common::sys(vaults::clone_vault(&w.db, &w.control, &u.id, &v, None, "org")).await),
                "propose a property" => allowed(ontology::propose(&w.db, &u.id, Some(&v), &price()).await),
                "decide a property" => {
                    ontology::propose(&w.db, &w.owner.id, Some(&v), &price()).await.unwrap();
                    allowed(property::decide_property(&w.db, &u.id, &v, "product", "price", property::PropertyDecision::Approve).await)
                }
                "decide a metric" => {
                    ontology::propose(&w.db, &w.owner.id, Some(&v), &avg_price()).await.unwrap();
                    property::decide_property(&w.db, &w.owner.id, &v, "product", "price", property::PropertyDecision::Approve).await.unwrap();
                    allowed(metric::decide_metric(&w.db, &u.id, &v, "product", "avg_price", metric::MetricDecision::Approve).await)
                }
                "run a metric" => {
                    ontology::propose(&w.db, &w.owner.id, Some(&v), &avg_price()).await.unwrap();
                    let args = metric::EvalArgs { metric: "avg_price".into(), vault_id: Some(rid::RecordIdExt::to_string(&v)), allow_unapproved: true, ..Default::default() };
                    allowed(metric::eval(&w.db, &u.id, &args).await)
                }
                "auto-map records" => {
                    let args = ontology::automap::AutomapArgs { vault_id: Some(rid::RecordIdExt::to_string(&v)), ..Default::default() };
                    allowed(ontology::automap::automap(&w.org, &w.org.settings, &u.id, &args).await)
                }
                "merge" => {
                    let own = common::sys(vaults::default_vault_id(&w.db, &u.id)).await.unwrap();
                    allowed(common::sys(vaults::merge_vaults(&w.db, &w.control, &u.id, &v, &own, None, "org")).await)
                }
                _ => unreachable!(),
            };
            check(op, who, got, want[i]);
        }
    }
    }))
    .await;
}

#[tokio::test]
async fn entity_row_operations_matrix() {
    common::sys(Box::pin(async {
    let w = world().await;
    // Row-level checks treat a non-member as "not found" (None/false), not a 403.
    for who in WHOS {
        let v = w.vault().await;
        let e = entities::upsert_entity(&w.db, &w.owner.id, "person", "Alice", None, Some(&v)).await.unwrap();
        let eid: RecordId = rid::parse(&e.id).unwrap();
        let mem = entities::add_memory(&w.db, &w.owner.id, &eid, "likes tea", None, "world").await.unwrap();
        let mid: RecordId = rid::parse(&mem.id).unwrap();
        let u = w.user(who);
        let member_like = matches!(who, Owner | Member);
        let reads = member_like || matches!(who, Contributor | Viewer);

        let got = entities::get_entity(&w.db, &w.control, &u.id, &eid).await.unwrap().is_some();
        check("get entity", who, got, reads);
        let got = changed(who, entities::update_entity(&w.db, &u.id, &eid, Some("Alicia"), None, None).await.map(|o| o.is_some()));
        check("update entity", who, got, member_like);
        let got = changed(who, entities::update_memory(&w.db, &u.id, &mid, Some("likes coffee"), None).await.map(|o| o.is_some()));
        check("update memory", who, got, member_like);
        let got = allowed(entities::add_memory(&w.db, &u.id, &eid, "new", None, "world").await);
        check("add memory", who, got, member_like);
        ontology::propose(&w.db, &w.owner.id, Some(&v), &price()).await.unwrap();
        w.db.test_raw().query("UPDATE ontology_property SET status = 'approved' WHERE vault = $v").bind(("v", v.clone())).await.unwrap().check().unwrap();
        let product = entities::upsert_entity(&w.db, &w.owner.id, "product", "Latte", None, Some(&v)).await.unwrap();
        let pid: RecordId = rid::parse(&product.id).unwrap();
        let value = serde_json::json!(4.5);
        let set = property::SetProperty { entity_id: &pid, property: "price", value: &value, unit: None, as_of: None, source_record_id: None };
        let res = property::set_property(&w.db, &u.id, set).await;
        if let Err(e) = &res {
            // the write looks the entity up among those the caller may change: none for a non-member or a viewer
            assert_eq!(e.status, axum::http::StatusCode::NOT_FOUND, "no entity this caller may change: {e:?}");
        }
        check("set property", who, res.is_ok(), member_like);
        let got = changed(who, entities::delete_memory(&w.db, &u.id, &mid).await);
        check("delete memory", who, got, member_like);
        let got = changed(who, entities::delete_entity(&w.db, &u.id, &eid).await);
        check("delete entity", who, got, member_like);
        // whatever was refused, the owner still reads the row a viewer or an outsider could not change
        if !member_like {
            let kept = entities::get_entity(&w.db, &w.control, &w.owner.id, &eid).await.unwrap();
            assert!(kept.is_some(), "{who:?} must not have deleted the entity");
        }
    }
    }))
    .await;
}

#[tokio::test]
async fn leave_and_invitation_rules() {
    common::sys(Box::pin(async {
    let w = world().await;
    let v = w.vault().await;
    // a member leaves; a non-member leaving is a quiet no-op
    common::sys(vaults::leave_vault(&w.db, &w.member.id, &v)).await.unwrap();
    common::sys(vaults::leave_vault(&w.db, &w.outsider.id, &v)).await.unwrap();
    assert!(!allowed(common::sys(vaults::list_members(&w.db, &w.control, &w.member.id, &v)).await));
    // only the invitee can accept
    let v2 = w.vault().await;
    assert!(common::sys(vaults::accept_invitation(&w.db, &w.control, &w.outsider.id, &v2)).await.is_err());
    assert!(common::sys(vaults::accept_invitation(&w.db, &w.control, &w.pending.id, &v2)).await.is_ok());
    }))
    .await;
}

/// `authorize()` itself, every action for every kind of user, against the role matrix.
#[tokio::test]
async fn authorize_matches_the_role_matrix_for_every_action() {
    common::sys(Box::pin(async {
    use eunomia_backend::authz::{authorize, permits, Action, Role};
    let w = world().await;
    let v = w.vault().await;
    for who in WHOS {
        let role = match who {
            Owner => Some(Role::Owner),
            Member => Some(Role::Member),
            Contributor => Some(Role::Contributor),
            Viewer => Some(Role::Viewer),
            Pending | Outsider => None,
        };
        for action in Action::ALL {
            let got = authorize(&w.db, &w.user(who).id, action, &v).await;
            let want = role.is_some_and(|r| permits(r, action));
            assert_eq!(got.is_ok(), want, "{who:?} {action:?}");
            match got {
                Ok(scope) => assert_eq!((scope.vault(), Some(scope.role())), (&v, role)),
                Err(e) => assert_eq!((e.status, e.code.as_str()), (axum::http::StatusCode::FORBIDDEN, "vault.forbidden")),
            }
        }
    }
    }))
    .await;
}

/// #273: downloading a whole space as files is an owner's, by role and by scope. Not a boundary (a member can
/// read every page), a policy about files leaving Cupel.
#[tokio::test]
async fn exporting_a_space_is_an_owners_alone() {
    common::sys(Box::pin(async {
        use eunomia_backend::authz::{authorize, Action};
        let w = world().await;
        let v = w.vault().await;
        for who in WHOS {
            let got = authorize(&w.db, &w.user(who).id, Action::Export, &v).await;
            assert_eq!(got.is_ok(), who == Owner, "{who:?}");
            if let Err(e) = got {
                assert_eq!(e.code.as_str(), "vault.forbidden", "{who:?}");
            }
        }
        assert_eq!(Action::Export.scope(), eunomia_backend::scopes::VAULTS_ADMIN);
        assert!(Action::ALL.contains(&Action::Export));
    }))
    .await;
}

/// #269: the settings that decide what connected AI apps may load from a space are an owner's.
#[tokio::test]
async fn managing_a_spaces_settings_is_an_owners_alone() {
    common::sys(Box::pin(async {
        use eunomia_backend::authz::{authorize, Action};
        let w = world().await;
        let v = w.vault().await;
        for who in WHOS {
            let got = authorize(&w.db, &w.user(who).id, Action::ManageSettings, &v).await;
            assert_eq!(got.is_ok(), who == Owner, "{who:?}");
        }
        assert_eq!(Action::ManageSettings.scope(), eunomia_backend::scopes::VAULTS_ADMIN);
    }))
    .await;
}

/// A viewer reads a space and changes nothing in it, and the role is given and taken like any other.
#[tokio::test]
async fn a_viewer_reads_and_changes_nothing() {
    common::sys(Box::pin(async {
        use eunomia_backend::sources::routing;
        let w = world().await;
        let v = w.vault().await;
        let vid = rid::RecordIdExt::to_string(&v);
        let (owner, viewer, member) = (&w.owner.id, &w.viewer.id, &w.member.id);

        // the membership row holds the role, and the member list shows it
        let listed = common::sys(vaults::list_members(&w.db, &w.control, viewer, &v)).await.unwrap();
        let roles = serde_json::to_value(&listed).unwrap().to_string();
        assert!(roles.contains("\"viewer\""), "{roles}");

        // a write is a 403 that says why
        let e = entities::upsert_entity(&w.db, viewer, "person", "Bob", None, Some(&v)).await.unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (axum::http::StatusCode::FORBIDDEN, "vault.forbidden"));
        assert!(e.message.contains("viewers can read"), "{}", e.message);

        // a token restricted to the space defaults to it: still no write for a viewer, with no vault named
        let token = || eunomia_backend::authz::Caller {
            actor: eunomia_backend::authz::Actor { kind: "token", id: "api_token:viewer-fixture".into() },
            scopes: eunomia_backend::scopes::ALL.iter().map(|s| s.to_string()).collect(),
            vault: Some(v.clone()),
            expires_at: None,
        };
        let e = eunomia_backend::authz::with_caller(token(), entities::upsert_entity(&w.db, viewer, "person", "Zed", None, None)).await.unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (axum::http::StatusCode::FORBIDDEN, "vault.forbidden"), "{e:?}");
        let e = eunomia_backend::authz::with_caller(token(), eunomia_backend::answers::save(&w.db, viewer, None, "q", "a", &[])).await.unwrap_err();
        assert_eq!(e.status, axum::http::StatusCode::FORBIDDEN, "{e:?}");
        assert!(eunomia_backend::authz::with_caller(token(), entities::list_entities(&w.db, viewer, None, None, None, 0)).await.is_ok());
        assert!(eunomia_backend::authz::with_caller(token(), entities::upsert_entity(&w.db, member, "person", "Zed", None, None)).await.is_ok());

        // readable, not writable
        assert!(common::sys(vaults::accessible_vault_ids(&w.db, viewer)).await.unwrap().contains(&v));
        assert!(!common::sys(vaults::writable_vault_ids(&w.db, viewer)).await.unwrap().contains(&v));
        assert!(common::sys(vaults::writable_vault_ids(&w.db, member)).await.unwrap().contains(&v));

        // a viewer's connector cannot be pointed at the space, a member's can
        let to_space = routing::Routing { default_vault: Some(vid.clone()), rules: Vec::new() };
        assert!(common::sys(routing::validate(&w.db, viewer, "github", to_space.clone())).await.is_err());
        assert!(common::sys(routing::validate(&w.db, member, "github", to_space.clone())).await.is_ok());

        // only an owner changes roles, and only to a known role
        assert!(!allowed(common::sys(vaults::set_member_role(&w.db, &w.control, viewer, &v, &w.viewer.email, "member")).await));
        let bad = common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.viewer.email, "admin")).await.unwrap_err();
        assert_eq!(bad.status, axum::http::StatusCode::BAD_REQUEST);
        let bad = common::sys(vaults::invite_member(&w.db, &w.control, owner, &v, &w.spare.email, "admin")).await.unwrap_err();
        assert_eq!(bad.status, axum::http::StatusCode::BAD_REQUEST);

        // promoted, the same person writes; demoted, a member stops writing at once
        common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.viewer.email, "member")).await.unwrap();
        assert!(allowed(entities::upsert_entity(&w.db, viewer, "person", "Bob", None, Some(&v)).await));
        common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.member.email, "viewer")).await.unwrap();
        assert!(!allowed(entities::upsert_entity(&w.db, member, "person", "Carol", None, Some(&v)).await));
        assert!(common::sys(routing::validate(&w.db, member, "github", to_space)).await.is_err());
        assert!(allowed(entities::list_entities(&w.db, member, None, Some(&v), None, 0).await));

        // the last owner cannot make themselves a viewer
        assert!(common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.owner.email, "viewer")).await.is_err());

        // a viewer leaves like anyone else
        common::sys(vaults::leave_vault(&w.db, member, &v)).await.unwrap();
        assert!(!allowed(entities::list_entities(&w.db, member, None, Some(&v), None, 0).await));
    }))
    .await;
}

/// A contributor reads a space and adds documents to it, manages their own uploads, and changes nothing else.
#[tokio::test]
async fn a_contributor_uploads_documents_and_changes_nothing_else() {
    common::sys(Box::pin(async {
        use eunomia_backend::documents::{self, Upload};
        use eunomia_backend::sources::routing;
        let w = world().await;
        let v = w.vault().await;
        let vid = rid::RecordIdExt::to_string(&v);
        let (owner, contributor, member, viewer) = (&w.owner.id, &w.contributor.id, &w.member.id, &w.viewer.id);
        let up = |name: &str, replace: Option<String>| Upload {
            filename: name.into(),
            media_type: Some("text/plain".into()),
            bytes: format!("{name} says hello").into_bytes(),
            replace,
            vault: Some(vid.clone()),
        };
        let refused = |e: &eunomia_backend::error::AppError, what: &str| {
            assert_eq!((e.status, e.code.as_str()), (axum::http::StatusCode::FORBIDDEN, "vault.forbidden"), "{what}: {e:?}");
            assert!(e.message.contains("contributors can add documents to vault") && e.message.contains("but not change anything else"), "{what}: {}", e.message);
        };

        // the member list shows the role
        let listed = common::sys(vaults::list_members(&w.db, &w.control, contributor, &v)).await.unwrap();
        assert!(serde_json::to_value(&listed).unwrap().to_string().contains("\"contributor\""));

        // uploading is allowed; a viewer's upload is refused with the viewer message
        let mine = documents::upload(&w.org, contributor, up("mine.txt", None)).await.unwrap();
        assert_eq!(mine.vault, vid);
        let e = documents::upload(&w.org, viewer, up("viewer.txt", None)).await.unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (axum::http::StatusCode::FORBIDDEN, "vault.forbidden"));
        assert!(e.message.contains("viewers can read"), "{}", e.message);
        let theirs = documents::upload(&w.org, member, up("theirs.txt", None)).await.unwrap();

        // everything else that writes is a 403 with the contributor message
        let e = entities::upsert_entity(&w.db, contributor, "person", "Bob", None, Some(&v)).await.unwrap_err();
        refused(&e, "entity upsert");
        let e = common::sys(vaults::clone_vault(&w.db, &w.control, contributor, &v, None, "org")).await.unwrap_err();
        refused(&e, "clone");
        assert!(!allowed(common::sys(vaults::rename_vault(&w.db, &w.control, contributor, &v, "Renamed")).await));
        assert!(!allowed(common::sys(vaults::invite_member(&w.db, &w.control, contributor, &v, &w.spare.email, "member")).await));
        assert!(allowed(entities::list_entities(&w.db, contributor, None, Some(&v), None, 0).await));
        assert!(documents::get(&w.org, contributor, &theirs.id, None).await.is_ok(), "a contributor reads what others uploaded");

        // readable, not a place a connector may write
        assert!(common::sys(vaults::accessible_vault_ids(&w.db, contributor)).await.unwrap().contains(&v));
        assert!(!common::sys(vaults::writable_vault_ids(&w.db, contributor)).await.unwrap().contains(&v));
        let to_space = routing::Routing { default_vault: Some(vid.clone()), rules: Vec::new() };
        assert!(common::sys(routing::validate(&w.db, contributor, "github", to_space)).await.is_err());

        // their own document: replace, reindex, delete
        let revised = documents::upload(&w.org, contributor, up("mine-v2.txt", Some(mine.id.clone()))).await.unwrap();
        assert_eq!((revised.id.as_str(), revised.revision), (mine.id.as_str(), 2));
        assert!(documents::reindex(&w.org, contributor, &mine.id).await.is_ok());
        // a member's document: refused (not "not found": the contributor can read it)
        let e = documents::upload(&w.org, contributor, up("hijack.txt", Some(theirs.id.clone()))).await.unwrap_err();
        refused(&e, "replace someone else's document");
        let e = documents::reindex(&w.org, contributor, &theirs.id).await.unwrap_err();
        refused(&e, "reindex someone else's document");
        let e = documents::delete(&w.org, contributor, &theirs.id).await.unwrap_err();
        refused(&e, "delete someone else's document");
        assert!(documents::get(&w.org, member, &theirs.id, None).await.is_ok(), "the member's document is untouched");
        // a member and an owner manage anyone's
        assert!(documents::reindex(&w.org, member, &mine.id).await.is_ok());
        let r = documents::delete(&w.org, contributor, &mine.id).await; assert!(r.is_ok(), "{r:?}");
        // a viewer manages none; an outsider does not see the document at all
        let e = documents::delete(&w.org, viewer, &theirs.id).await.unwrap_err();
        assert_eq!(e.status, axum::http::StatusCode::NOT_FOUND, "{e:?}");
        let e = documents::delete(&w.org, &w.outsider.id, &theirs.id).await.unwrap_err();
        assert_eq!(e.status, axum::http::StatusCode::NOT_FOUND, "{e:?}");

        // the role is given, changed and refused like any other
        let bad = common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.member.email, "admin")).await.unwrap_err();
        assert_eq!(bad.status, axum::http::StatusCode::BAD_REQUEST);
        assert!(bad.message.contains("contributor"), "{}", bad.message);
        let bad = common::sys(vaults::invite_member(&w.db, &w.control, owner, &v, &w.spare.email, "uploader")).await.unwrap_err();
        assert_eq!(bad.status, axum::http::StatusCode::BAD_REQUEST);
        assert!(!allowed(common::sys(vaults::set_member_role(&w.db, &w.control, contributor, &v, &w.contributor.email, "owner")).await));
        // a member made a contributor stops writing entities but keeps uploading; a contributor made a member writes
        common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.member.email, "contributor")).await.unwrap();
        refused(&entities::upsert_entity(&w.db, member, "person", "Carol", None, Some(&v)).await.unwrap_err(), "demoted member");
        assert!(documents::upload(&w.org, member, up("again.txt", None)).await.is_ok());
        common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.contributor.email, "member")).await.unwrap();
        assert!(allowed(entities::upsert_entity(&w.db, contributor, "person", "Bob", None, Some(&v)).await));
        common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.viewer.email, "contributor")).await.unwrap();
        assert!(documents::upload(&w.org, viewer, up("promoted.txt", None)).await.is_ok());

        // the last owner cannot make themselves a contributor; a contributor leaves like anyone else
        assert!(common::sys(vaults::set_member_role(&w.db, &w.control, owner, &v, &w.owner.email, "contributor")).await.is_err());
        common::sys(vaults::leave_vault(&w.db, viewer, &v)).await.unwrap();
        assert!(!allowed(entities::list_entities(&w.db, viewer, None, Some(&v), None, 0).await));
    }))
    .await;
}

/// A connector's Drive files are routed to its default vault only where its owner may write there.
#[tokio::test]
async fn drive_files_route_only_to_a_vault_the_owner_may_write() {
    common::sys(Box::pin(async {
        use eunomia_backend::sources::composio::routed_vault;
        let w = world().await;
        let v = w.vault().await;
        let vid = rid::RecordIdExt::to_string(&v);
        let routing = serde_json::json!({ "default_vault": vid });
        for (who, want) in [(Owner, true), (Member, true), (Contributor, false), (Viewer, false), (Pending, false), (Outsider, false)] {
            let got = routed_vault(&w.db, &w.user(who).id, &routing).await.unwrap();
            assert_eq!(got.is_some(), want, "{who:?}");
        }
        assert_eq!(routed_vault(&w.db, &w.owner.id, &serde_json::json!({})).await.unwrap(), None);
    }))
    .await;
}
