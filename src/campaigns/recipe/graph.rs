use super::{
    ensure, sha256_hex, BTreeMap, BTreeSet, BatchItem, Context, Deserialize, JsonSchema, Record,
    Result, Serialize, ToSchema, WorkflowDataset, MAX_EXPANDED_TICKETS, TS,
};
use crate::campaigns::plan::waves;

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToSchema, TS)]
#[ts(export)]
pub struct RecipeStage {
    pub name: String,
    pub workflow: String,
    #[serde(default)]
    #[ts(optional, as = "Option<Record>")]
    pub columns: Record,
    #[serde(default)]
    #[ts(optional, as = "Option<Record>")]
    pub shared: Record,
    #[serde(default)]
    #[ts(optional, as = "Option<Vec<String>>")]
    pub depends_on: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToSchema, TS)]
#[ts(export)]
pub struct GroupReview {
    #[serde(flatten)]
    pub stage: RecipeStage,
    pub group_by: Vec<String>,
}

impl WorkflowDataset {
    pub(super) fn expand_graph(&self, stages: &[RecipeStage]) -> Result<Vec<BatchItem>> {
        let recipe = &self.recipe;
        let review = recipe.group_review.as_ref();
        ensure!(!stages.is_empty(), "Supply at least one stage");
        ensure!(
            stages.len() <= MAX_EXPANDED_TICKETS / self.rows.len(),
            "A batch supports up to {MAX_EXPANDED_TICKETS} tickets"
        );
        let names: BTreeSet<_> = stages.iter().map(|s| &s.name).collect();
        ensure!(names.len() == stages.len(), "Duplicate stage name");
        for stage in stages.iter().chain(review.map(|r| &r.stage)) {
            ensure!(
                !stage.name.trim().is_empty() && !stage.workflow.trim().is_empty(),
                "Each stage needs a name and workflow"
            );
            ensure!(
                stage.columns.keys().all(|f| !stage.shared.contains_key(f)),
                "Ambiguous mapping in stage {}",
                stage.name
            );
            let deps: BTreeSet<_> = stage.depends_on.iter().collect();
            ensure!(
                deps.len() == stage.depends_on.len() && deps.is_subset(&names),
                "Unknown or repeated prerequisite in stage {}",
                stage.name
            );
        }
        let blockers = stages
            .iter()
            .map(|s| (s.name.clone(), s.depends_on.iter().cloned().collect()))
            .collect();
        let order = waves(blockers, |_| ())?;
        let groups = review
            .map(|r| r.groups(self, stages))
            .transpose()?
            .unwrap_or_default();
        let limit = MAX_EXPANDED_TICKETS.saturating_sub(groups.len()) / stages.len();
        let mut by_stage = BTreeMap::<String, Vec<BatchItem>>::new();
        let definitions: BTreeMap<_, _> = stages.iter().map(|s| (&s.name, s)).collect();
        for name in order.into_iter().flatten() {
            let stage = definitions[&name];
            let mut columns = recipe.columns.clone();
            let mut shared = recipe.shared.clone();
            columns.retain(|f, _| !stage.shared.contains_key(f));
            shared.retain(|f, _| !stage.columns.contains_key(f));
            columns.extend(stage.columns.clone());
            shared.extend(stage.shared.clone());
            let mut items = self.expand_workflow(&stage.workflow, &columns, &shared, limit)?;
            for (i, item) in items.iter_mut().enumerate() {
                let deps = stage.depends_on.iter().map(|d| &by_stage[d][i]);
                item.depends_on = deps.clone().map(|d| d.reference.clone()).collect();
                if let Some(base) = &item.record_identity {
                    let identities: BTreeSet<_> = deps.map(|d| &d.record_identity).collect();
                    item.record_identity = Some(sha256_hex(&serde_json::to_vec(&(
                        "stage", base, &name, identities,
                    ))?));
                }
                item.reference = format!("{}-{name}", item.reference);
            }
            by_stage.insert(name, items);
        }
        let mut reviews = Vec::new();
        if let Some(review) = review {
            let variants = by_stage[&stages[0].name].len() / self.rows.len();
            reviews = review.tickets(recipe, groups, &by_stage, variants)?;
        }
        let mut items = Vec::new();
        for stage in stages {
            items.extend(
                by_stage
                    .remove(&stage.name)
                    .context("Missing expanded stage")?,
            );
        }
        items.extend(reviews);
        Ok(items)
    }
}

impl GroupReview {
    fn groups(
        &self,
        dataset: &WorkflowDataset,
        stages: &[RecipeStage],
    ) -> Result<BTreeMap<Record, Vec<usize>>> {
        let mut groups: BTreeMap<Record, Vec<usize>> = BTreeMap::new();

        ensure!(
            !stages.iter().any(|s| s.name == self.stage.name),
            "Duplicate review stage name"
        );
        ensure!(
            !dataset.recipe.key_columns.is_empty(),
            "Group reviews require stable row keys"
        );
        ensure!(
            !self.group_by.is_empty() && !self.stage.depends_on.is_empty(),
            "Group reviews need group columns and prerequisites"
        );
        ensure!(
            self.stage
                .columns
                .values()
                .all(|c| self.group_by.contains(c)),
            "Review mappings must use group columns"
        );
        for (index, row) in dataset.rows.iter().enumerate() {
            let key = self
                .group_by
                .iter()
                .map(|c| {
                    let value = row
                        .get(c)
                        .filter(|v| !v.trim().is_empty())
                        .with_context(|| format!("Row {} needs group column {c}", index + 1))?;
                    Ok((c.clone(), value.clone()))
                })
                .collect::<Result<Record>>()?;
            groups.entry(key).or_default().push(index);
        }
        Ok(groups)
    }

    fn tickets(
        &self,
        recipe: &super::WorkflowRecipe,
        groups: BTreeMap<Record, Vec<usize>>,
        by_stage: &BTreeMap<String, Vec<BatchItem>>,
        variants: usize,
    ) -> Result<Vec<BatchItem>> {
        let stage = &self.stage;
        let mut reviews = Vec::with_capacity(groups.len());
        for (group, rows) in groups {
            let mut deps = BTreeMap::new();
            for dep in &stage.depends_on {
                for row in &rows {
                    for item in &by_stage[dep][row * variants..(row + 1) * variants] {
                        deps.insert(
                            item.record_identity
                                .as_ref()
                                .context("Missing group member identity")?,
                            item.reference.clone(),
                        );
                    }
                }
            }
            let mut values = stage.shared.clone();
            values.extend(
                stage
                    .columns
                    .iter()
                    .map(|(field, column)| (field.clone(), group[column].clone())),
            );
            let identity = sha256_hex(&serde_json::to_vec(&(
                "group_review",
                &recipe.source,
                &recipe.collection,
                &stage.name,
                &stage.workflow,
                group,
                &values,
                deps.keys().collect::<Vec<_>>(),
            ))?);
            reviews.push(BatchItem {
                reference: format!("group-{identity}"),
                record_identity: Some(identity),
                template: stage.workflow.clone(),
                collection: Some(recipe.collection.clone()),
                project: values.get("project").cloned(),
                summary: values.get("summary").cloned(),
                values: values.into_iter().collect(),
                depends_on: deps.into_values().collect(),
                ..BatchItem::default()
            });
        }
        Ok(reviews)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn graph() -> Value {
        json!({"recipe":{"collection":"dev_kanban","source":"cases","key_columns":["id"],
            "columns":{"summary":"id"},"shared":{"project":"cases"},"repeat":{"variant":["x","y"]},
            "stages":[{"name":"proof","workflow":"TASK","depends_on":["author"],"shared":{"summary":"Evidence"}},
                      {"name":"author","workflow":"TASK","columns":{"project":"lang"}}],
            "group_review":{"name":"review","workflow":"TASK","group_by":["lang"],"depends_on":["proof"]}},
            "rows":[{"id":"a","lang":"Rust"},{"id":"b","lang":"C"}]})
    }

    fn expand(input: Value) -> Result<Vec<BatchItem>> {
        serde_json::from_value::<WorkflowDataset>(input)?.expand()
    }

    #[test]
    fn test_graph_repeat_edges_group_boundaries_and_stage_overrides() {
        let items = expand(graph()).unwrap();
        assert_eq!(items.len(), 10);
        for (proof, author) in items[..4].iter().zip(&items[4..8]) {
            assert_eq!(
                proof.depends_on.as_slice(),
                std::slice::from_ref(&author.reference)
            );
            assert_eq!(proof.values["variant"], author.values["variant"]);
            assert_eq!(proof.values["summary"], "Evidence");
            assert_eq!(proof.values["project"], "cases");
            assert!(["Rust", "C"].contains(&author.values["project"].as_str()));
        }
        for (review, proofs) in items[8..].iter().zip([&items[2..4], &items[0..2]]) {
            let refs: BTreeSet<_> = proofs.iter().map(|i| &i.reference).collect();
            assert_eq!(review.depends_on.iter().collect::<BTreeSet<_>>(), refs);
        }
    }

    #[test]
    fn test_graph_rejects_invalid_definitions_and_excess_group_count() {
        for (pointer, value, error) in [
            ("/recipe/stages/0/name", json!("author"), "Duplicate stage"),
            (
                "/recipe/stages/0/depends_on",
                json!(["missing"]),
                "prerequisite",
            ),
            (
                "/recipe/stages/1",
                json!({"name":"author","workflow":"TASK","depends_on":["proof"]}),
                "cycle",
            ),
            (
                "/recipe/stages/0/shared",
                json!({"variant":"x"}),
                "more than one mapping",
            ),
            (
                "/recipe/group_review/group_by",
                json!(["missing"]),
                "group column",
            ),
            ("/recipe/key_columns", json!([]), "stable row keys"),
            (
                "/recipe/repeat/variant",
                json!((0..2500).map(|v| v.to_string()).collect::<Vec<_>>()),
                "10000 tickets",
            ),
        ] {
            let mut input = graph();
            *input.pointer_mut(pointer).unwrap() = value;
            assert!(
                expand(input).unwrap_err().to_string().contains(error),
                "{pointer}"
            );
        }
    }
}
