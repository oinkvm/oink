//! Offline splits on real loopback owners and disposable stores.
use super::*;

async fn separate(nodes: &[Running]) {
    for node in nodes {
        node.group.sleep();
    }
    assert!(
        until(|| nodes.iter().all(|n| n
            .group
            .call(|o| Ok(o.sleeping && o.sessions.is_empty() && o.links.links().links.is_empty()))
            .unwrap()))
        .await
    );
    nodes[0].group.remove_member(nodes[1].identity.id()).unwrap();
    nodes[1].group.remove_member(nodes[0].identity.id()).unwrap();
    for node in nodes {
        node.group.wake();
    }
}

fn split(nodes: &[Running], group: GroupId) -> bool {
    nodes
        .iter()
        .all(|node| node.group.applied().group == group && node.group.members().members.len() == 1)
}

fn nearby(source: &Running, target: &Running) -> api::PairTarget {
    let peer = target.identity.id();
    let address = target.links.local_addr();
    let advert = target.group.call(|o| Ok(o.advert.borrow().clone())).unwrap();
    source
        .group
        .call(move |o| {
            o.sighting(Sighting {
                advert,
                addrs: vec![address],
                source: oink_network::discovery::Source::Mdns,
            });
            Ok(())
        })
        .unwrap();
    api::PairTarget::NearbyDevice { device: peer.into() }
}

fn begin(node: &Running, target: api::PairTarget) -> String {
    let api::PairReply::Value(api::Started::Started { pair_id }) =
        node.group.start_pairing([8; 16], operation().0, target).unwrap()
    else {
        panic!("start")
    };
    pair_id
}

async fn failed(node: &Running, pair: &str, case: &str) -> api::PairProblem {
    let problem = || {
        node.group
            .pairings()
            .sessions
            .iter()
            .find(|s| s.id == pair)
            .and_then(|s| s.terminal.clone())
    };
    assert!(
        until(|| problem().is_some()).await,
        "{case}: {:?}",
        node.group.pairings()
    );
    problem().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutual_offline_removal_pairs_both_directions_with_original_journals() {
    let nodes = start(fresh(2)).await;
    let group = nodes[1].group.applied().group;
    let first = request(&nodes[0], &nodes[1], [4; 16]).await;
    let code = accept(&nodes[0], &nodes[1], &first).await;
    submit(&nodes[1], &first, 1, code);
    complete(&nodes[0], &nodes[1], &first).await;
    for source in [0, 1] {
        assert!(until(|| ready(&nodes)).await);
        separate(&nodes).await;
        let (a, b) = (&nodes[source], &nodes[1 - source]);
        a.group.initialize_displays(vec![display("manual")]).unwrap();
        a.group
            .edit_layout(Box::new(|_| {}), dto::LayoutSource::Manual)
            .unwrap();
        assert!(split(&nodes, group));
        let target = if source == 0 {
            nearby(a, b)
        } else {
            let found = query(a, b, [8; 16]).await;
            assert!(until(|| a.links.links().by_peer(b.identity.id()).is_none()).await);
            assert!(split(&nodes, group));
            api::PairTarget::PreparedQuery {
                query_id: found.query_id,
                generation: found.generation,
            }
        };
        let pair = begin(a, target);
        let code = accept(a, b, &pair).await;
        assert!(split(&nodes, group));
        for node in &nodes {
            node.group
                .call(|o| {
                    assert!(o.sessions.values().all(|link| !link.ready));
                    assert!(!o.journal.recoveries().unwrap().is_empty());
                    Ok(())
                })
                .unwrap();
        }
        a.group
            .call(|o| {
                let proposed = o.sessions.keys().find_map(|id| o.repair_source(*id)).unwrap();
                let layout = v1::layout::register_value(&proposed.layout().unwrap()).unwrap();
                assert_eq!(layout.source().unwrap(), dto::LayoutSource::Manual);
                assert_eq!(layout.devices().unwrap().0.len(), 1);
                Ok(())
            })
            .unwrap();
        submit(b, &pair, 1, code);
        complete(a, b, &pair).await;
        assert!(until(|| ready(&nodes)).await);
        assert_eq!(a.group.applied().group, group);
        assert_eq!(b.group.applied().group, group);
    }
    stop(&nodes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_repair_keeps_both_rosters_until_verified_and_durable() {
    for case in ["decline", "cancel", "wrong", "disconnect", "write"] {
        let nodes = start(same_group(2)).await;
        assert!(until(|| ready(&nodes)).await);
        separate(&nodes).await;
        let (a, b) = (&nodes[0], &nodes[1]);
        let group = a.group.applied().group;
        let before = nodes
            .iter()
            .map(|n| n.group.applied().roster_digest)
            .collect::<Vec<_>>();
        let pair = begin(a, nearby(a, b));
        let show_code_revision = || {
            a.group
                .pairings()
                .sessions
                .iter()
                .find(|s| s.id == pair && s.phase == 1)
                .map(|s| s.revision.0)
        };
        assert!(
            until(|| show_code_revision().is_some() && b.group.pairings().requests.iter().any(|r| r.id == pair)).await,
            "{case}"
        );
        if case == "decline" {
            let revision = b.group.pairings().requests[0].revision.0;
            assert_eq!(
                b.group.decline_pairing(pair.clone(), revision).unwrap(),
                api::PairReply::Value(api::Accepted::Accepted)
            );
        } else {
            let displayed = show_code_revision().unwrap();
            let code = accept(a, b, &pair).await;
            match case {
                "disconnect" => b.group.sleep(),
                "write" => {
                    // Fail only group-state writes, not the pairing event journal.
                    let path = a.directory.path().join(group_store::STATE_FILE);
                    std::fs::rename(&path, path.with_extension("saved")).unwrap();
                    std::fs::create_dir(&path).unwrap();
                    submit(b, &pair, 1, code);
                }
                "wrong" | "cancel" => {
                    let revision = if case == "wrong" {
                        let wrong = if code == "123456" { "654321" } else { "123456" };
                        submit(b, &pair, 1, wrong.into());
                        assert!(
                            until(|| a
                                .group
                                .pairings()
                                .sessions
                                .iter()
                                .any(|s| s.id == pair && s.feedback == api::Feedback::Wrong))
                            .await
                        );
                        assert!(split(&nodes, group));
                        // An actual attempt changed the view. A stale command
                        // must fail without deciding a later, current Cancel.
                        assert!(matches!(
                            a.group.cancel_pairing(pair.clone(), displayed).unwrap(),
                            api::PairReply::Problem(api::PairRejection::Problem { problem })
                                if problem.code == dto::PairCode::StaleRevision.number()
                        ));
                        show_code_revision().unwrap()
                    } else {
                        displayed
                    };
                    assert_eq!(
                        a.group.cancel_pairing(pair.clone(), revision).unwrap(),
                        api::PairReply::Value(api::CancelResult::Cancelled),
                        "{case}"
                    );
                }
                _ => unreachable!(),
            }
        }
        let problem = failed(a, &pair, case).await;
        let expected = match case {
            "decline" => dto::PairCode::Declined,
            "cancel" | "wrong" => dto::PairCode::CancelledLocally,
            "disconnect" => dto::PairCode::LinkLost,
            "write" => dto::PairCode::LocalStorageFailed,
            _ => unreachable!(),
        };
        assert_eq!(problem.code, expected.number(), "{case}");
        assert!(split(&nodes, group), "{case}");
        for (node, digest) in nodes.iter().zip(before) {
            assert_eq!(node.group.applied().roster_digest, digest);
            assert!(
                node.group
                    .call(|o| Ok(o.repair.is_none() && o.pending_revocation.is_none()))
                    .unwrap()
            );
        }
        stop(&nodes).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn previously_removed_third_member_blocks_singleton_repair() {
    let mut states = same_group(3);
    states.pop();
    let nodes = start(states).await;
    // C has no running owner. Its notification must survive the A/B split.
    let third = identities(3)[2].id();
    let group = nodes[0].group.applied().group;
    assert!(until(|| nodes[0].group.members().members.iter().any(|m| !m.is_self && m.online)).await);
    separate(&nodes).await;
    let active = begin(&nodes[0], nearby(&nodes[0], &nodes[1]));
    assert_eq!(failed(&nodes[0], &active, "active third").await.code, 28);
    assert!(nodes[1].group.pairings().requests.is_empty());
    for node in &nodes {
        assert_eq!(node.group.members().members.len(), 2);
        node.group.remove_member(third).unwrap();
    }
    assert!(split(&nodes, group));
    let pair = begin(&nodes[0], nearby(&nodes[0], &nodes[1]));
    assert_eq!(failed(&nodes[0], &pair, "past third").await.code, 28);
    assert!(nodes[1].group.pairings().requests.is_empty());
    assert!(split(&nodes, group));
    stop(&nodes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remover_initiating_notifies_stale_peer_without_pairing() {
    let mut states = same_group(2);
    let keys = identities(2);
    let anchor = states[0].group();
    let roster = states[0].state.roster().unwrap();
    let current = State::verify(
        states[0].to_wire(),
        Anchor {
            group: anchor,
            root: roster.root_id().unwrap().0,
        },
    )
    .unwrap();
    let removed = current.roster().remove(&keys[0], keys[1].id(), None, 3).unwrap();
    states[0].state = current.with_roster(&removed).unwrap().wire().clone();
    let nodes = start_with_hints(states, Some(&[])).await;
    let pair = begin(&nodes[0], nearby(&nodes[0], &nodes[1]));
    assert!(until(|| nodes[1].group.applied().group != anchor).await);
    assert_eq!(failed(&nodes[0], &pair, "one-sided removal").await.code, 33);
    assert_eq!(nodes[0].group.applied().group, anchor);
    for node in &nodes {
        assert_eq!(node.group.members().members.len(), 1);
        assert!(node.group.pairings().requests.is_empty());
    }
    stop(&nodes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crossed_removal_checks_choose_one_initiator_and_still_require_code() {
    let nodes = start(same_group(2)).await;
    assert!(until(|| ready(&nodes)).await);
    separate(&nodes).await;
    let group = nodes[0].group.applied().group;
    let targets = [nearby(&nodes[0], &nodes[1]), nearby(&nodes[1], &nodes[0])];
    // Establish one selected C0, then enqueue both starts before either
    // config owner can consume a peer request.
    let _query = query(&nodes[0], &nodes[1], [7; 16]).await;
    let barrier = Arc::new(std::sync::Barrier::new(2));
    for (node, target) in nodes.iter().zip(targets) {
        let gate = barrier.clone();
        node.group.send(move |owner| {
            gate.wait();
            let result = owner.start_pairing([8; 16], operation().0, target);
            gate.wait();
            assert!(matches!(result, Ok(api::PairReply::Value(_))));
        });
    }
    assert!(until(|| nodes.iter().any(|n| !n.group.pairings().requests.is_empty())).await);
    assert!(split(&nodes, group));
    let receiver = usize::from(nodes[0].group.pairings().requests.is_empty());
    let (a, b) = (&nodes[1 - receiver], &nodes[receiver]);
    assert!(a.group.pairings().requests.is_empty());
    assert_eq!(b.group.pairings().requests.len(), 1);
    let pair = b.group.pairings().requests[0].id.clone();
    let code = accept(a, b, &pair).await;
    assert!(split(&nodes, group));
    submit(b, &pair, 1, code);
    complete(a, b, &pair).await;
    assert!(until(|| ready(&nodes)).await);
    stop(&nodes).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn verified_repair_with_failed_projection_keeps_a_durable_singleton() {
    let nodes = start(same_group(2)).await;
    assert!(until(|| ready(&nodes)).await);
    separate(&nodes).await;
    let (a, b) = (&nodes[0], &nodes[1]);
    let original = a.group.applied().group;
    let pair = begin(a, nearby(a, b));
    let code = accept(a, b, &pair).await;
    set_application_failure(a, true);
    submit(b, &pair, 1, code);
    assert_eq!(
        failed(a, &pair, "projection").await.code,
        dto::PairCode::LocalStorageFailed.number()
    );
    let saved = group_store::load(&a.directory.path().join(group_store::STATE_FILE), a.identity.id())
        .unwrap()
        .unwrap();
    assert_ne!(saved.group(), original);
    assert_eq!(b.group.applied().group, original);
    assert!(!a.links.links().ready(b.identity.id()));
    assert!(!b.links.links().ready(a.identity.id()));
    set_application_failure(a, false);
    assert!(until(|| a.group.applied().group == saved.group()).await);
    assert_eq!(a.group.members().members.len(), 1);
    stop(&nodes).await;
}
