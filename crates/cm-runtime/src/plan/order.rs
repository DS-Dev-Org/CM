// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.
// 来自 CM（Codex Modloader），原仓库 https://github.com/DSLZL/CM，作者 DSLZL。

//! 扩展点只在同一资源内排序。环成员退出后继续处理其余贡献。
use super::{BTreeMap, BTreeSet, Contribution, LoadError, failure};
use crate::ext::{self, Cardinality, ResourceRule, Stability};
use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
pub struct Binding {
    pub owner: String,
    pub point: &'static str,
    pub stability: Stability,
    pub contribution: Contribution,
    pub active: bool,
}
impl Binding {
    pub fn key(&self) -> String {
        format!("{}::{}", self.owner, self.contribution.id)
    }
    pub fn resource(&self) -> &str {
        &self.contribution.resource
    }
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Extensions {
    pub bindings: Vec<Binding>,
    pub notices: Vec<String>,
    pub disabled: BTreeMap<String, Vec<String>>,
}
impl Extensions {
    pub fn at<'a>(
        &'a self,
        point: &'a str,
        resource: &'a str,
    ) -> impl DoubleEndedIterator<Item = &'a Binding> {
        self.bindings
            .iter()
            .filter(move |b| b.active && b.point == point && b.resource() == resource)
    }
    pub fn active(&self, owner: &str, id: &str) -> bool {
        self.bindings
            .iter()
            .any(|b| b.active && b.owner == owner && b.contribution.id == id)
    }
    pub fn disabled_by(&self, id: &str) -> Option<String> {
        self.disabled.get(id).map(|owners| owners.join(", "))
    }
}
pub(super) type Edges = BTreeSet<(String, String)>;

fn reaches(edges: &Edges, from: &str, to: &str) -> bool {
    let mut todo = vec![from];
    let mut seen = BTreeSet::new();
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        for (a, b) in edges {
            if a == id {
                if b == to {
                    return true;
                }
                todo.push(b);
            }
        }
    }
    false
}

fn ordered(mut remaining: Vec<Binding>, edges: &Edges, notices: &mut Vec<String>) -> Vec<Binding> {
    let mut result = vec![];
    while !remaining.is_empty() {
        let keys: BTreeSet<_> = remaining.iter().map(Binding::key).collect();
        if let Some(index) = remaining.iter().position(|item| {
            let key = item.key();
            !edges.iter().any(|(a, b)| b == &key && keys.contains(a))
        }) {
            result.push(remaining.remove(index));
        } else {
            let cycle: Vec<_> = keys
                .iter()
                .filter(|id| reaches(edges, id, id))
                .cloned()
                .collect();
            notices.push(format!(
                "Order cycle at {}:{} disabled {}",
                remaining[0].point,
                remaining[0].resource(),
                cycle.join(", ")
            ));
            remaining.retain_mut(|b| {
                if cycle.contains(&b.key()) {
                    b.active = false;
                    result.push(b.clone());
                    false
                } else {
                    true
                }
            });
        }
    }
    result
}

fn matches(item: &Binding, reference: &str) -> bool {
    reference == item.owner || reference == item.key()
}

pub(super) fn resolve(
    hooks: BTreeMap<String, (&str, Contribution)>,
    dependencies: &Edges,
    selection: &crate::config::Selection,
) -> Result<(Extensions, Edges), LoadError> {
    let mut out = Extensions::default();
    let mut all_edges = Edges::new();
    let mut groups: BTreeMap<(&str, String), Vec<Binding>> = BTreeMap::new();
    for (key, enabled) in &selection.modules {
        if !crate::modules::can_disable(key) {
            return Err(failure(
                "contribution_contract",
                "",
                None,
                &format!("module {key} is not open"),
            ));
        }
        if !enabled {
            out.disabled.insert(key.clone(), vec!["user".into()]);
        }
    }
    for (_, (owner, contribution)) in hooks {
        let point = ext::point(&contribution.kind);
        groups
            .entry((point.id, contribution.resource.clone()))
            .or_default()
            .push(Binding {
                owner: owner.into(),
                point: point.id,
                stability: point.stability,
                contribution,
                active: true,
            });
    }
    for ((id, resource), mut items) in groups {
        let point = ext::point(&items[0].contribution.kind);
        let slot = format!("{id}:{resource}");
        items.sort_by_key(|item| {
            selection
                .enabled
                .iter()
                .position(|s| s == &item.owner)
                .unwrap_or(usize::MAX)
        });
        if point.cardinality == Cardinality::Exclusive {
            let names = items.iter().map(Binding::key).collect::<Vec<_>>();
            if items.len() > 1
                && (matches!(
                    point.resource,
                    ResourceRule::ToolName
                        | ResourceRule::Cli
                        | ResourceRule::Slash
                        | ResourceRule::Service
                ) || items
                    .iter()
                    .map(|i| &i.owner)
                    .collect::<BTreeSet<_>>()
                    .len()
                    != items.len())
            {
                return Err(failure(
                    "runtime_name_collision",
                    &items[0].owner,
                    None,
                    &format!(
                        "duplicate {slot} claimed by {}. Use replacement instead.",
                        names.join(", ")
                    ),
                ));
            }
            let chosen = matches!(
                id,
                "command.replace"
                    | "ui.theme"
                    | "ui.key"
                    | "ui.slot.statusbar.right"
                    | "ui.statusbar.replace"
                    | "tool.replace"
                    | "tool.schedule"
                    | "command.rename"
                    | "security.sandbox"
                    | "security.approval"
            )
            .then(|| {
                selection
                    .exclusive
                    .get(&slot)
                    .or_else(|| selection.exclusive.get(id))
            })
            .flatten();
            if chosen.is_some() || items.len() > 1 || id == "ui.theme" {
                for b in &mut items {
                    b.active = chosen == Some(&b.owner);
                }
                if !items.iter().any(|b| b.active) {
                    out.notices.push(format!("No active replacement at {slot} among {}. Choose an owner in [exclusive] \"{slot}\".",names.join(", ")));
                }
            }
            out.bindings.extend(items);
            continue;
        }
        let mut edges = Edges::new();
        let user = selection
            .order
            .get(&slot)
            .or_else(|| selection.order.get(id));
        for a in &items {
            for b in &items {
                if a.owner != b.owner && reaches(dependencies, &a.owner, &b.owner) {
                    edges.insert((a.key(), b.key()));
                }
            }
            let c = &a.contribution;
            for (refs, before) in [(&c.order_before, true), (&c.order_after, false)] {
                for reference in refs {
                    let mut found = false;
                    for b in items.iter().filter(|b| matches(b, reference)) {
                        found = true;
                        if user.is_some_and(|list| {
                            [a, b]
                                .iter()
                                .all(|item| list.iter().any(|r| matches(item, r)))
                        }) {
                            continue;
                        }
                        edges.insert(if before {
                            (a.key(), b.key())
                        } else {
                            (b.key(), a.key())
                        });
                    }
                    if !found {
                        return Err(failure(
                            "missing_hook",
                            &a.owner,
                            Some(&c.id),
                            &format!("no contribution {reference} at {slot}"),
                        ));
                    }
                }
            }
        }
        if let Some(list) = user {
            if list.len() > 128 || list.iter().collect::<BTreeSet<_>>().len() != list.len() {
                return Err(failure("hook_reference", "", None, "invalid user order"));
            }
            let ranked: Vec<_> = list
                .iter()
                .flat_map(|name| items.iter().filter(|b| matches(b, name)).map(Binding::key))
                .collect();
            for pair in ranked.windows(2) {
                edges.insert((pair[0].clone(), pair[1].clone()));
            }
        }
        out.bindings
            .extend(ordered(items, &edges, &mut out.notices));
        all_edges.extend(edges);
    }
    for b in out.bindings.iter().filter(|b| b.active) {
        let key = match b.contribution.kind {
            crate::ext::Kind::ModuleDisable => b.resource().to_string(),
            crate::ext::Kind::ToolDisable => format!("tools.{}", b.resource()),
            crate::ext::Kind::CommandHide => format!("commands.{}", b.resource()),
            _ => continue,
        };
        out.disabled.entry(key).or_default().push(b.owner.clone());
    }
    if out.at("tool.replace", "web_search").next().is_none() {
        for b in &mut out.bindings {
            if b.point == "tool.wrap" && b.resource() == "web_search" && b.active {
                b.active = false;
                out.notices.push(format!("{}: wrapping web_search requires an active tool.replace:web_search mod. Default search is unchanged.",b.owner));
            }
        }
    }
    Ok((out, all_edges))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn group(
        before: &[(&'static str, &'static str)],
    ) -> BTreeMap<String, (&'static str, Contribution)> {
        ["a", "b", "c"]
            .into_iter()
            .map(|owner| {
                let c:Contribution=serde_json::from_value(serde_json::json!({
                "id":"wrap","kind":"tool_around","capability":"tool.edit","resource":"apply_patch",
                "before":before.iter().filter(|(a,_)|*a==owner).map(|(_,b)|*b).collect::<Vec<_>>()
            })).unwrap();
                (format!("{owner}::wrap"), (owner, c))
            })
            .collect()
    }
    #[test]
    fn installation_user_order_and_dependencies() {
        let mut sel = crate::config::absent(vec!["b".into(), "a".into(), "c".into()]);
        let order = |edges: &Edges, sel: &crate::config::Selection| {
            resolve(group(&[]), edges, sel)
                .unwrap()
                .0
                .bindings
                .into_iter()
                .map(|b| b.owner)
                .collect::<Vec<_>>()
        };
        assert_eq!(order(&Edges::new(), &sel), ["b", "a", "c"]);
        assert_eq!(
            order(&Edges::from([("c".into(), "b".into())]), &sel),
            ["a", "c", "b"]
        );
        sel.order
            .insert("tool.wrap".into(), vec!["c".into(), "a".into(), "b".into()]);
        let (out, _) = resolve(group(&[("a", "c")]), &Edges::new(), &sel).unwrap();
        assert_eq!(
            out.at("tool.wrap", "apply_patch")
                .map(|b| b.owner.as_str())
                .collect::<Vec<_>>(),
            ["c", "a", "b"]
        );
    }
    #[test]
    fn cycle_does_not_disable_followers() {
        let (out, _) = resolve(
            group(&[("a", "b"), ("b", "a"), ("a", "c")]),
            &Edges::new(),
            &crate::config::absent(vec![]),
        )
        .unwrap();
        assert_eq!(
            out.at("tool.wrap", "apply_patch").next().unwrap().owner,
            "c"
        );
        assert!(out.notices[0].contains("a::wrap, b::wrap"));
        assert!(!out.notices[0].contains("c::wrap"));
    }
}
