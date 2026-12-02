use crate::state::{slice, text};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub struct ReviewGroup {
    pub members: Vec<usize>,
    pub item: Value,
    pub targets: Vec<String>,
    pub chosen: BTreeSet<usize>,
    pub confirmed: bool,
    pub automatic: bool,
    pub deferred: bool,
    pub edits: BTreeMap<usize, String>,
    pub candidate_page: usize,
}
impl ReviewGroup {
    pub fn equal_count(&self) -> bool {
        !self.targets.is_empty()
            && self.targets.len() == self.members.len()
            && self.item["kind"] != "manual"
            && slice(&self.item, "proposals").iter().all(Value::is_null)
    }
}

fn targets(item: &Value) -> Vec<String> {
    slice(item, "candidates")
        .iter()
        .map(|candidate| {
            let row = &candidate["row"];
            json!([row[0], row[1], row[2]]).to_string()
        })
        .collect()
}

impl ReviewGroup {
    pub fn result_ready(&self, candidate: usize) -> bool {
        let proposal = &self.item["proposals"][candidate];
        if proposal.is_null() {
            return true;
        }
        if let Some(edited) = self.edits.get(&candidate) {
            return proposal["batch_old"]
                .as_str()
                .is_none_or(|old| edited.contains(old));
        }
        proposal["replacement"].is_string()
    }
}

pub struct MigrationForm {
    pub open: bool,
    pub plan: Value,
    pub groups: Vec<ReviewGroup>,
    pub selected: Option<usize>,
    pub filter: String,
    pub show_confirmed: bool,
    pub show_deferred: bool,
    pub find_offset: Option<u64>,
    pub find_table: bool,
    pub error: String,
    pub stale: bool,
    pub keyword: String,
    pub search_message: String,
}
impl MigrationForm {
    pub fn new(plan: Value) -> Self {
        let mut groups: Vec<ReviewGroup> = Vec::new();
        let mut positions = HashMap::<(String, Vec<String>), usize>::new();
        let automatic: HashMap<_, _> = slice(&plan, "automatic")
            .iter()
            .filter_map(|choice| {
                Some((
                    choice["item"].as_u64()? as usize,
                    choice["candidate"].as_u64()? as usize,
                ))
            })
            .collect();
        for (index, item) in slice(&plan, "items").iter().enumerate() {
            let staged = automatic.get(&index).copied();
            let targets = targets(item);
            let key = text(item, "group_key");
            let signature = (
                if staged.is_some()
                    || key.is_empty()
                    || targets.is_empty()
                    || slice(item, "proposals").iter().any(|p| !p.is_null())
                    || item["equivalent_group"] == false
                {
                    format!("ungrouped-{index}")
                } else {
                    key
                },
                targets.clone(),
            );
            if let Some(&position) = positions.get(&signature) {
                groups[position].members.push(index);
            } else {
                positions.insert(signature, groups.len());
                groups.push(ReviewGroup {
                    members: vec![index],
                    item: item.clone(),
                    targets,
                    chosen: staged.into_iter().collect(),
                    confirmed: staged.is_some(),
                    automatic: staged.is_some(),
                    deferred: false,
                    edits: BTreeMap::new(),
                    candidate_page: 0,
                });
            }
        }
        let selected = groups.iter().position(|group| !group.confirmed);
        Self {
            open: true,
            plan,
            groups,
            selected,
            filter: String::new(),
            show_confirmed: false,
            show_deferred: false,
            find_offset: None,
            find_table: false,
            error: String::new(),
            stale: false,
            keyword: String::new(),
            search_message: String::new(),
        }
    }
    fn item_key(item: &Value) -> String {
        json!([item["group_key"], item["row_id"], item["slot"]]).to_string()
    }
    fn candidate_key(item: &Value, candidate: usize) -> Value {
        json!([item["candidates"][candidate], item["proposals"][candidate]])
    }
    pub fn progress(&self) -> Value {
        let mut decisions = BTreeMap::new();
        let mut resume = BTreeMap::new();
        for group in &self.groups {
            let choices = group.confirmed && !group.automatic;
            if !group.deferred && !choices {
                continue;
            }
            let key = group
                .members
                .iter()
                .map(|&index| Self::item_key(&self.plan["items"][index]))
                .collect::<Vec<_>>()
                .join("|");
            let targets: Vec<_> = group
                .chosen
                .iter()
                .filter(|_| choices)
                .map(|&candidate| {
                    json!([
                        Self::candidate_key(&group.item, candidate),
                        group.edits.get(&candidate)
                    ])
                })
                .collect();
            if choices {
                for (&index, &candidate) in group.members.iter().zip(&group.chosen) {
                    let item = &self.plan["items"][index];
                    resume.insert(Self::item_key(item), &item["candidates"][candidate]["row"]);
                }
            }
            decisions.insert(key, json!({"deferred":group.deferred,"targets":targets}));
        }
        json!({"game":self.plan["game"],"version":self.plan["version"],"decisions":decisions,"resume":resume})
    }
    pub fn restore_progress(&mut self, progress: &Value) {
        if self.plan["game"] != progress["game"] || self.plan["version"] != progress["version"] {
            return;
        }
        for index in 0..self.groups.len() {
            let group = &self.groups[index];
            let key = group
                .members
                .iter()
                .map(|&item| Self::item_key(&self.plan["items"][item]))
                .collect::<Vec<_>>()
                .join("|");
            let saved = &progress["decisions"][key];
            if saved["deferred"] == true {
                self.groups[index].confirmed = false;
                self.groups[index].deferred = true;
                continue;
            }
            let Some(targets) = saved["targets"]
                .as_array()
                .filter(|targets| !targets.is_empty())
            else {
                continue;
            };
            if group.automatic || targets.len() > group.members.len() {
                continue;
            }
            let restored = targets
                .iter()
                .map(|target| {
                    let candidate = (0..group.targets.len()).find(|&candidate| {
                        Self::candidate_key(&group.item, candidate) == target[0]
                            && !self.reserved(index, candidate)
                    })?;
                    Some((candidate, target[1].as_str().map(str::to_owned)))
                })
                .collect::<Option<Vec<_>>>();
            if let Some(restored) = restored {
                let group = &mut self.groups[index];
                for (candidate, edit) in restored {
                    group.chosen.insert(candidate);
                    if let Some(edit) = edit {
                        group.edits.insert(candidate, edit);
                    }
                }
                group.confirmed = group
                    .chosen
                    .iter()
                    .all(|&candidate| group.result_ready(candidate));
                if !group.confirmed {
                    group.chosen.clear();
                    group.edits.clear();
                }
            }
        }
        self.sync_selection();
    }
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.trim().to_lowercase();
        self.groups
            .iter()
            .enumerate()
            .filter(|(_, group)| {
                group.confirmed == self.show_confirmed && group.deferred == self.show_deferred
            })
            .filter(|(_, g)| {
                format!(
                    "{} {} {}",
                    text(&g.item, "original"),
                    text(&g.item, "replacement"),
                    bajptr_project::model::title(&text(&g.item, "table"))
                )
                .to_lowercase()
                .contains(&needle)
            })
            .map(|(i, _)| i)
            .collect()
    }
    pub fn sync_selection(&mut self) {
        let visible = self.visible();
        if !visible.iter().any(|&i| Some(i) == self.selected) {
            self.select(visible.first().copied());
        }
    }
    pub fn next(&mut self) {
        let visible = self.visible();
        let next = self
            .selected
            .and_then(|old| visible.iter().copied().find(|&i| i > old))
            .or_else(|| visible.first().copied());
        self.select(next);
    }
    pub fn select(&mut self, selected: Option<usize>) {
        if self.selected != selected {
            self.selected = selected;
            self.find_offset = None;
            self.find_table = false;
            self.keyword.clear();
            self.search_message.clear();
        }
    }
    pub fn defer(&mut self, index: usize) {
        let group = &mut self.groups[index];
        group.confirmed = false;
        group.deferred = true;
        self.next();
    }
    pub fn suggested(&self, index: usize) -> Option<usize> {
        let group = &self.groups[index];
        (group.targets.len() == 1
            && !group.equal_count()
            && group.result_ready(0)
            && !self.reserved(index, 0))
        .then_some(0)
    }
    pub fn reserved(&self, group: usize, candidate: usize) -> bool {
        let target = &self.groups[group].targets[candidate];
        self.groups.iter().enumerate().any(|(i, g)| {
            i != group && g.confirmed && g.chosen.iter().any(|&c| &g.targets[c] == target)
        })
    }
    pub fn has_competing(&self, index: usize) -> bool {
        self.groups.iter().enumerate().any(|(i, g)| {
            i != index
                && g.targets.iter().enumerate().any(|(candidate, target)| {
                    (!g.confirmed || g.chosen.contains(&candidate))
                        && self.groups[index].targets.contains(target)
                })
        })
    }
    pub fn can_confirm(&self, index: usize) -> bool {
        let group = &self.groups[index];
        let selected: Vec<_> = if group.equal_count() {
            (0..group.targets.len()).collect()
        } else if group.chosen.is_empty() {
            self.suggested(index).into_iter().collect()
        } else {
            group.chosen.iter().copied().collect()
        };
        !self.stale
            && !group.confirmed
            && !group.deferred
            && !selected.is_empty()
            && selected.len() <= group.members.len()
            && selected
                .iter()
                .all(|&c| !self.reserved(index, c) && group.result_ready(c))
    }
    pub fn confirm(&mut self, index: usize) -> bool {
        if !self.can_confirm(index) {
            return false;
        }
        let suggested = self.suggested(index);
        let group = &mut self.groups[index];
        if group.equal_count() {
            group.chosen = (0..group.targets.len()).collect();
        } else if group.chosen.is_empty() {
            group.chosen.extend(suggested);
        }
        group.confirmed = true;
        self.error.clear();
        self.next();
        true
    }
    pub fn confirmed_count(&self) -> usize {
        self.groups
            .iter()
            .filter(|g| g.confirmed)
            .map(|g| g.chosen.len())
            .sum()
    }
    pub fn payload(&self) -> Value {
        let choices: Vec<_> = self
            .groups
            .iter()
            .filter(|g| g.confirmed)
            .flat_map(|g| {
                g.members.iter().zip(&g.chosen).map(|(&item, &candidate)| {
                    let mut choice = json!({"item":item,"candidate":candidate});
                    if let Some(edit) = g.edits.get(&candidate) {
                        choice["text"] = json!(edit);
                    }
                    choice
                })
            })
            .collect();
        json!({"nonce":self.plan["nonce"],"revision":self.plan["revision"],"choices":choices})
    }
    pub fn apply_search_result(&mut self, data: &Value) {
        if data["nonce"] != self.plan["nonce"] {
            return;
        }
        let Some(item_index) = data["item"].as_u64().map(|n| n as usize) else {
            return;
        };
        let Some(index) = self
            .groups
            .iter()
            .position(|g| g.members.contains(&item_index) && !g.confirmed)
        else {
            return;
        };
        let added = data["added"].as_u64().unwrap_or_default();
        let total = data["total"].as_u64().unwrap_or_default();
        let occupied = data["occupied"].as_u64().unwrap_or_default();
        let next = data["offset"].as_u64().unwrap_or_default() + 30;
        self.find_offset = (next < total).then_some(next);
        self.search_message = if total == 0 {
            "新版底稿中没有匹配文本。".into()
        } else if total > 30 {
            format!("找到 {total} 段，已加入 {added} 个候选。可输入更具体的文字。")
        } else if occupied > 0 {
            format!("已加入 {added} 个候选，{occupied} 段已有新版修改。")
        } else {
            format!("已加入 {added} 个候选。")
        };
        if added == 0 {
            return;
        }
        let item = data["value"].clone();
        self.plan["items"][item_index] = item.clone();
        let group = &mut self.groups[index];
        if group.members.len() > 1 {
            group.members.retain(|&member| member != item_index);
            group.item = self.plan["items"][group.members[0]].clone();
            group.chosen.clear();
            self.groups.insert(
                index + 1,
                ReviewGroup {
                    members: vec![item_index],
                    targets: targets(&item),
                    item,
                    chosen: BTreeSet::new(),
                    confirmed: false,
                    automatic: false,
                    deferred: false,
                    edits: BTreeMap::new(),
                    candidate_page: 0,
                },
            );
            self.selected = Some(index + 1);
        } else {
            group.targets = targets(&item);
            group.item = item;
            group.candidate_page = (group.targets.len().saturating_sub(added as usize)) / 20;
            self.selected = Some(index);
        }
    }
    pub fn toggle_context(&mut self, index: usize, candidates: &[usize], checked: bool) {
        if self.groups[index].confirmed {
            return;
        }
        if !checked {
            for c in candidates {
                self.groups[index].chosen.remove(c);
            }
            return;
        }
        let group = &self.groups[index];
        let mut next = group.chosen.clone();
        next.extend(candidates);
        if next.len() > group.members.len() || candidates.iter().any(|&c| self.reserved(index, c)) {
            return;
        }
        self.groups[index].chosen = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    fn item(key: &str, targets: &[i64]) -> Value {
        json!({"group_key":key,"original":"神秘","replacement":"神奇","table":"Text","candidates":targets.iter().map(|id|json!({"row":["Text",id,0,"神秘"],"context":format!("上下文{id}")})).collect::<Vec<_>>()})
    }
    #[test]
    fn equivalent_records_confirm_once_and_never_expand_the_saved_scope() {
        let mut form = MigrationForm::new(
            json!({"items":[item("same",&[1,2]),item("same",&[1,2]),item("single",&[3]),item("subset",&[4,5,6])]}),
        );
        assert_eq!(form.groups.len(), 3);
        assert!(form.can_confirm(0) && form.can_confirm(1));
        assert!(form.confirm(0));
        assert!(form.confirm(1));
        assert_eq!(form.confirmed_count(), 3);
        assert_eq!(form.selected, Some(2));
        let payload = form.payload();
        assert_eq!(slice(&payload, "choices").len(), 3);
        assert_eq!(payload["choices"][0], json!({"item":0,"candidate":0}));
        assert_eq!(payload["choices"][1], json!({"item":1,"candidate":1}));
        form.toggle_context(2, &[0, 1], true);
        assert!(form.groups[2].chosen.is_empty());
        form.toggle_context(2, &[1], true);
        assert!(form.confirm(2));
        assert_eq!(form.confirmed_count(), 4);
        assert!(form.selected.is_none());
        form.show_confirmed = true;
        form.sync_selection();
        assert_eq!(form.selected, Some(0));
        assert_eq!(
            form.groups
                .iter()
                .filter(|g| g.confirmed)
                .flat_map(|g| g.chosen.iter().map(|&c| &g.targets[c]))
                .collect::<HashSet<_>>()
                .len(),
            4
        );
    }
    #[test]
    fn saved_review_restores_only_an_unchanged_candidate_and_result() {
        let mut value = item("one", &[1]);
        value["row_id"] = json!(17);
        value["slot"] = json!(0);
        value["proposals"] = json!([{"replacement":"新版结果","editable":true}]);
        let plan = json!({"game":"game","version":"new","items":[value]});
        let mut form = MigrationForm::new(plan.clone());
        assert!(form.confirm(0));
        let saved = form.progress();
        let mut reopened = MigrationForm::new(plan.clone());
        reopened.restore_progress(&saved);
        assert_eq!(reopened.confirmed_count(), 1);

        let mut changed = plan;
        changed["items"][0]["proposals"][0]["replacement"] = json!("变化后的结果");
        let mut reopened = MigrationForm::new(changed);
        reopened.restore_progress(&saved);
        assert_eq!(reopened.confirmed_count(), 0);
    }

    #[test]
    fn competing_replacements_are_never_bulk_confirmed_or_assigned_twice() {
        let mut form = MigrationForm::new(json!({"items":[item("one",&[1]),item("other",&[1])]}));
        assert!(form.has_competing(0) && form.has_competing(1));
        assert!(form.confirm(0));
        assert!(!form.confirm(1));
        assert_eq!(form.confirmed_count(), 1);
    }
}
