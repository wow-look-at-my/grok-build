//! The catalog as a tree: model, then provider, then endpoint tier.

use std::collections::{BTreeMap, HashMap, HashSet};

use agent_client_protocol as acp;
use indexmap::IndexMap;
use xai_grok_sampling_types::model_endpoint::{
    ModelEndpoint, ModelEndpointCatalog, pin_model, split_pinned_model,
};
use xai_grok_sampling_types::{endpoint_meta, favorite_meta, loaded_in_vram_meta, provider_meta};

use crate::slash::commands::model_order::{is_batch_model, newest_first};

/// Between the levels of a full path.
const PATH_SEPARATOR: &str = " \u{203A} ";
/// The label of the endpoint with no variant.
const STANDARD_TIER: &str = "standard";
/// The tier suffixes of a Fireworks router id. A longer one precedes the one it ends with.
const ROUTER_TIERS: [&str; 5] = ["ultrafast", "fast", "turbo", "flex", "spot"];
/// Words that ask for a speed. They match every row, because most listings report no speed.
const SPEED_UNITS: [&str; 7] = [
    "tok/s",
    "tok/sec",
    "tokens/s",
    "tokens/sec",
    "t/s",
    "tps",
    "toks",
];

/// Names one level below the model list. It holds tokens, so it survives a rebuild of the tree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TreePath {
    pub model: String,
    pub provider: Option<String>,
}

/// One endpoint tier: what a pick selects.
#[derive(Debug, Clone)]
pub struct TierLeaf {
    /// The catalog id, or the pinned id.
    pub id: String,
    pub label: String,
    pub endpoint: Option<ModelEndpoint>,
    /// Speed and price, without the parts nobody reported.
    pub facts: String,
    search: String,
}

/// One way to reach a model.
#[derive(Debug, Clone)]
pub struct ProviderNode {
    /// What a row shows, for example `local (localhost:1234)` or `Fireworks`.
    pub label: String,
    /// The name alone, for a list of several.
    pub short: String,
    /// For example `via openrouter`.
    pub detail: String,
    /// Typed after the model's token to open this node.
    pub token: String,
    /// The catalog id with no endpoint pin.
    pub plain_id: String,
    pub tiers: Vec<TierLeaf>,
}

/// One logical model.
#[derive(Debug, Clone)]
pub struct ModelNode {
    pub name: String,
    /// Each opens this node when typed. The first is the one a row inserts.
    pub tokens: Vec<String>,
    pub plain_id: String,
    pub favorite: bool,
    pub loaded_in_vram: Option<bool>,
    pub providers: Vec<ProviderNode>,
    search: String,
}

/// A row of any level, for a picker to draw.
#[derive(Debug, Clone)]
pub struct TreeRow {
    pub label: String,
    pub detail: String,
    /// The id a pick selects. `None` for a row that opens a level.
    pub leaf: Option<String>,
    pub opens: Option<TreePath>,
    /// The catalog id of what the row names.
    pub model_id: String,
    pub favorite: bool,
    pub loaded_in_vram: Option<bool>,
}

#[derive(Debug, Clone, Default)]
pub struct ModelTree {
    /// Favorites first, then the newest of each family.
    pub models: Vec<ModelNode>,
    /// Where each selectable id sits, by lower-cased id.
    leaves: HashMap<String, (usize, usize, usize)>,
}

/// One catalog entry, read for the tree.
struct Entry<'a> {
    id: &'a str,
    name: &'a str,
    provider: Option<&'a str>,
    host: Option<&'a str>,
    favorite: bool,
    loaded_in_vram: Option<bool>,
    facts: String,
    slug: Slug,
}

/// What a wire slug says about the model.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Slug {
    text: String,
    vendor: Option<String>,
    base: String,
    /// The provider's own tier, from a Fireworks router id.
    tier: Option<&'static str>,
    fireworks: bool,
}

/// Lower case, with a `.` between digits as `-`.
fn normalized(text: &str) -> String {
    let lower = text.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let digit = |at: Option<usize>| {
        at.and_then(|at| chars.get(at))
            .is_some_and(char::is_ascii_digit)
    };
    chars
        .iter()
        .enumerate()
        .map(|(at, c)| match c {
            '.' if digit(at.checked_sub(1)) && digit(Some(at + 1)) => '-',
            _ => *c,
        })
        .collect()
}

/// Fireworks spells `4.1` as `4p1`.
fn fireworks_versions(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let digit = |at: Option<usize>| {
        at.and_then(|at| chars.get(at))
            .is_some_and(char::is_ascii_digit)
    };
    chars
        .iter()
        .enumerate()
        .map(|(at, c)| match c {
            'p' if digit(at.checked_sub(1)) && digit(Some(at + 1)) => '-',
            _ => *c,
        })
        .collect()
}

impl Slug {
    fn read(id: &str, provider: Option<&str>) -> Self {
        let plain = split_pinned_model(id).map_or(id, |(plain, _)| plain);
        let text = provider
            .and_then(|provider| plain.strip_prefix(provider))
            .and_then(|rest| rest.strip_prefix('/'))
            .unwrap_or(plain);
        let normal = normalized(text);
        let (path, base) = match normal.rsplit_once('/') {
            Some((path, base)) => (Some(path), base),
            None => (None, normal.as_str()),
        };
        if let Some(kind) = normal
            .strip_prefix("accounts/fireworks/")
            .and_then(|rest| rest.split('/').next())
        {
            let base = fireworks_versions(base);
            let tier = ROUTER_TIERS
                .into_iter()
                .filter(|_| kind == "routers")
                .find(|tier| {
                    base.strip_suffix(tier)
                        .is_some_and(|rest| rest.len() > 1 && rest.ends_with('-'))
                });
            let base = match tier {
                Some(tier) => base
                    .strip_suffix(tier)
                    .map_or(base.as_str(), |rest| rest.trim_end_matches('-'))
                    .to_owned(),
                None => base,
            };
            return Self {
                text: text.to_owned(),
                vendor: None,
                base,
                tier,
                fireworks: true,
            };
        }
        // Without a provider the path is part of a key the user chose, and names no vendor.
        let vendor = provider
            .and(path)
            .and_then(|path| path.rsplit('/').next())
            .map(|vendor| {
                vendor
                    .chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
            })
            .filter(|vendor| !vendor.is_empty());
        Self {
            text: text.to_owned(),
            vendor,
            base: base.to_owned(),
            tier: None,
            fireworks: false,
        }
    }
}

/// Whether vendor names are spellings of one vendor, as `deepseek` and `deepseekai` are.
fn same_vendor(a: &str, b: &str) -> bool {
    a == b || (a.len().min(b.len()) >= 4 && (a.starts_with(b) || b.starts_with(a)))
}

fn usd(value: f64) -> String {
    if value == 0.0 || value >= 0.1 {
        return format!("${value:.2}");
    }
    let text = format!("{value:.4}");
    let short = text.trim_end_matches('0');
    if short.ends_with('.') {
        format!("${value:.2e}")
    } else {
        format!("${short}")
    }
}

fn facts(speed: Option<f64>, input: Option<f64>, output: Option<f64>) -> String {
    let speed = speed
        .filter(|speed| *speed > 0.0)
        .map(|speed| format!("{speed:.0} tok/s"));
    let input = input.map(|price| format!("{} in", usd(price)));
    let output = output.map(|price| format!("{} out", usd(price)));
    [speed, input, output]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" \u{00B7} ")
}

fn endpoint_facts(endpoint: &ModelEndpoint) -> String {
    facts(
        endpoint.tokens_per_sec,
        endpoint.input_usd_per_mtok,
        endpoint.output_usd_per_mtok,
    )
}

fn meta_facts(info: &acp::ModelInfo) -> String {
    let price = |key: &str| {
        info.meta
            .as_ref()
            .and_then(|meta| meta.get("pricing"))
            .and_then(|pricing| pricing.get(key))
            .and_then(serde_json::Value::as_f64)
    };
    facts(None, price("inputUsdPerMtok"), price("outputUsdPerMtok"))
}

/// The words of a tier, and the words people use for a fast one.
fn tier_words(variant: Option<&str>, service_tier: Option<&str>) -> String {
    let words = format!(
        "{} {}",
        variant.unwrap_or(STANDARD_TIER),
        service_tier.unwrap_or_default()
    )
    .to_lowercase();
    if fast_rank(&words) < NOT_FAST {
        format!("{words} superfast quick")
    } else {
        words
    }
}

const NOT_FAST: u8 = 3;

/// The faster the tier, the lower the rank.
fn fast_rank(tier: &str) -> u8 {
    let has = |word: &str| tier.split(['/', ' ']).any(|part| part == word);
    if has("ultrafast") {
        0
    } else if has("fast") || has("turbo") {
        1
    } else if has("priority") {
        2
    } else {
        NOT_FAST
    }
}

fn joined(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" \u{00B7} ")
}

/// The groups of one slug: each vendor apart, and an entry with no vendor in the only group there is.
fn split_by_vendor(members: Vec<usize>, entries: &[Entry<'_>]) -> Vec<Vec<usize>> {
    let vendor_of = |at: usize| {
        entries
            .get(at)
            .and_then(|entry| entry.slug.vendor.as_deref())
    };
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut unnamed = Vec::new();
    for at in members {
        let Some(vendor) = vendor_of(at) else {
            unnamed.push(at);
            continue;
        };
        match groups
            .iter_mut()
            .find(|(known, _)| same_vendor(known, vendor))
        {
            Some((_, group)) => group.push(at),
            None => groups.push((vendor.to_owned(), vec![at])),
        }
    }
    let mut groups: Vec<Vec<usize>> = groups.into_iter().map(|(_, group)| group).collect();
    if !unnamed.is_empty() {
        match groups.as_mut_slice() {
            [only] => {
                only.extend(unnamed);
                only.sort_unstable();
            }
            _ => groups.push(unnamed),
        }
    }
    groups
}

fn members<'a, 'e>(
    group: &'a [usize],
    entries: &'a [Entry<'e>],
) -> impl Iterator<Item = &'a Entry<'e>> {
    group.iter().filter_map(|at| entries.get(*at))
}

/// The name a group shows: the first written for a reader, not a slug.
fn group_name(group: &[usize], entries: &[Entry<'_>]) -> String {
    let written = |name: &str| name.contains(' ') || name.chars().any(char::is_uppercase);
    let named = || members(group, entries).filter(|entry| !entry.name.trim().is_empty());
    named()
        .find(|entry| written(entry.name))
        .or_else(|| named().next())
        .map(|entry| entry.name)
        .or_else(|| members(group, entries).next().map(|entry| entry.id))
        .unwrap_or_default()
        .to_owned()
}

/// Whether groups with one display name are one model that several providers spell differently.
fn can_merge(groups: &[&Vec<usize>], entries: &[Entry<'_>]) -> bool {
    let mut providers = HashSet::new();
    let mut vendors: Vec<&str> = Vec::new();
    for group in groups {
        let own: HashSet<&str> = members(group, entries)
            // A block with no provider is a route of its own.
            .map(|entry| entry.provider.unwrap_or(entry.id))
            .collect();
        if own.iter().any(|provider| !providers.insert(*provider)) {
            return false;
        }
        for vendor in members(group, entries).filter_map(|entry| entry.slug.vendor.as_deref()) {
            if vendors.iter().any(|known| !same_vendor(known, vendor)) {
                return false;
            }
            vendors.push(vendor);
        }
    }
    true
}

impl ModelTree {
    pub fn build(
        available: &IndexMap<acp::ModelId, acp::ModelInfo>,
        endpoints: &ModelEndpointCatalog,
        current: Option<&acp::ModelId>,
    ) -> Self {
        let plain_exists =
            |plain: &str| available.contains_key(&acp::ModelId::new(plain.to_owned()));
        let mut pins: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        let mut entries: Vec<Entry<'_>> = Vec::with_capacity(available.len());
        for (id, info) in available {
            let id_text = id.0.as_ref();
            if id_text.trim().is_empty() {
                continue;
            }
            let plain = match split_pinned_model(id_text) {
                Some((plain, tag)) if plain_exists(plain) => {
                    pins.entry(plain).or_default().push(tag);
                    continue;
                }
                Some((plain, _)) => plain,
                None => id_text,
            };
            if is_batch_model(plain) && current != Some(id) {
                continue;
            }
            let meta = info.meta.as_ref();
            let provider = provider_meta(meta);
            entries.push(Entry {
                id: id_text,
                name: &info.name,
                provider,
                host: endpoint_meta(meta),
                favorite: favorite_meta(meta),
                loaded_in_vram: loaded_in_vram_meta(meta),
                facts: meta_facts(info),
                slug: Slug::read(id_text, provider),
            });
        }
        // A pin the user runs belongs to the tree even when no listing names its endpoint.
        if let Some((plain, tag)) = current.and_then(|id| split_pinned_model(id.0.as_ref()))
            && plain_exists(plain)
        {
            pins.entry(plain).or_default().push(tag);
        }

        let mut by_base: IndexMap<&str, Vec<usize>> = IndexMap::new();
        for (at, entry) in entries.iter().enumerate() {
            by_base
                .entry(entry.slug.base.as_str())
                .or_default()
                .push(at);
        }
        let mut groups: Vec<Vec<usize>> = by_base
            .into_values()
            .flat_map(|members| split_by_vendor(members, &entries))
            .collect();

        let mut by_name: IndexMap<String, Vec<usize>> = IndexMap::new();
        for (at, group) in groups.iter().enumerate() {
            by_name
                .entry(normalized(&group_name(group, &entries)))
                .or_default()
                .push(at);
        }
        let mut shared_names: HashSet<String> = HashSet::new();
        for (name, same) in by_name.into_iter().filter(|(_, same)| same.len() > 1) {
            let named: Vec<&Vec<usize>> = same.iter().filter_map(|at| groups.get(*at)).collect();
            if !can_merge(&named, &entries) {
                shared_names.insert(name);
                continue;
            }
            let mut merged: Vec<usize> = Vec::new();
            for at in &same {
                if let Some(group) = groups.get_mut(*at) {
                    merged.append(group);
                }
            }
            merged.sort_unstable();
            if let Some(first) = same.first().and_then(|at| groups.get_mut(*at)) {
                *first = merged;
            }
        }
        groups.retain(|group| !group.is_empty());

        let mut models: Vec<ModelNode> = groups
            .iter()
            .map(|group| model_node(group, &entries, endpoints, &pins, &shared_names))
            .collect();
        models.sort_by(|a, b| {
            b.favorite
                .cmp(&a.favorite)
                .then_with(|| newest_first(&a.name, &b.name))
        });
        assign_tokens(&mut models, available);
        Self::indexed(models)
    }

    /// The same tree without the endpoint pins, for a setting that belongs to a catalog entry.
    pub fn without_pins(&self) -> Self {
        let mut models = self.models.clone();
        for model in &mut models {
            for provider in &mut model.providers {
                provider
                    .tiers
                    .retain(|leaf| split_pinned_model(&leaf.id).is_none());
            }
            model
                .providers
                .retain(|provider| !provider.tiers.is_empty());
        }
        models.retain(|model| !model.providers.is_empty());
        Self::indexed(models)
    }

    fn indexed(models: Vec<ModelNode>) -> Self {
        let mut leaves = HashMap::new();
        for (m, model) in models.iter().enumerate() {
            for (p, provider) in model.providers.iter().enumerate() {
                for (t, tier) in provider.tiers.iter().enumerate() {
                    leaves.entry(tier.id.to_lowercase()).or_insert((m, p, t));
                }
            }
        }
        Self { models, leaves }
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    fn at(&self, id: &str) -> Option<(&ModelNode, &ProviderNode, &TierLeaf)> {
        let (m, p, t) = self.leaves.get(&id.to_lowercase())?;
        let model = self.models.get(*m)?;
        let provider = model.providers.get(*p)?;
        Some((model, provider, provider.tiers.get(*t)?))
    }

    /// The leaf that `id` selects, ignoring case.
    pub fn leaf(&self, id: &str) -> Option<&TierLeaf> {
        self.at(id).map(|(_, _, leaf)| leaf)
    }

    /// The full path of `id`, without the levels that hold one child.
    pub fn path_label(&self, id: &str) -> Option<String> {
        self.at(id)
            .map(|(model, provider, leaf)| leaf_path(model, provider, leaf))
    }

    /// The level that lists `id`. `None` is the model list.
    pub fn parent_of(&self, id: &str) -> Option<TreePath> {
        let (model, provider, _) = self.at(id)?;
        if provider.tiers.len() > 1 {
            Some(TreePath {
                model: model.token().to_owned(),
                provider: (model.providers.len() > 1).then(|| provider.token.clone()),
            })
        } else if model.providers.len() > 1 {
            Some(TreePath {
                model: model.token().to_owned(),
                provider: None,
            })
        } else {
            None
        }
    }

    /// Whether `id` sits below the level that `path` names.
    pub fn is_below(&self, path: &TreePath, id: &str) -> bool {
        self.at(id).is_some_and(|(model, provider, _)| {
            model.has_token(&path.model)
                && path
                    .provider
                    .as_deref()
                    .is_none_or(|token| provider.token.eq_ignore_ascii_case(token))
        })
    }

    pub fn model_for_token(&self, token: &str) -> Option<&ModelNode> {
        self.models.iter().find(|model| model.has_token(token))
    }

    /// One row for each model.
    pub fn root_rows(&self) -> Vec<TreeRow> {
        self.models.iter().map(ModelNode::row).collect()
    }

    /// The rows of the level `path` names. Empty when the tree no longer has it.
    pub fn rows(&self, path: &TreePath) -> Vec<TreeRow> {
        let Some(model) = self.model_for_token(&path.model) else {
            return Vec::new();
        };
        let provider = match (&path.provider, model.providers.as_slice()) {
            (Some(token), providers) => providers
                .iter()
                .find(|provider| provider.token.eq_ignore_ascii_case(token)),
            (None, [only]) => Some(only),
            (None, _) => None,
        };
        match provider {
            Some(provider) => provider
                .tiers
                .iter()
                .map(|leaf| TreeRow {
                    label: leaf.label.clone(),
                    detail: joined(&[&leaf.facts, &provider.detail]),
                    leaf: Some(leaf.id.clone()),
                    opens: None,
                    model_id: leaf.id.clone(),
                    favorite: false,
                    loaded_in_vram: None,
                })
                .collect(),
            None if path.provider.is_some() => Vec::new(),
            None => model
                .providers
                .iter()
                .map(|provider| provider.row(model))
                .collect(),
        }
    }

    /// The rows every word of `query` matches: models by their own text, then
    /// endpoints for a query that names a provider or a tier.
    pub fn search(&self, query: &str) -> Vec<TreeRow> {
        let ask = Ask::read(query);
        if ask.words.is_empty() && ask.speed.is_none() && !ask.fast {
            return self.root_rows();
        }
        let mut found_models: Vec<((bool, usize), TreeRow)> = Vec::new();
        let mut found_leaves = Vec::new();
        for (m, model) in self.models.iter().enumerate() {
            let named = ask.words.iter().all(|word| model.search.contains(word));
            let single = model.single_leaf();
            if named && ask.speed.is_none()
                || single.is_some_and(|leaf| ask.matches(&model.search, &leaf.search))
            {
                let later = !ask
                    .words
                    .first()
                    .is_some_and(|word| model.search.starts_with(word.as_str()));
                found_models.push(((later, m), model.row()));
                continue;
            }
            for (p, provider) in model.providers.iter().enumerate() {
                for (t, leaf) in provider.tiers.iter().enumerate() {
                    if !ask.matches(&model.search, &leaf.search) {
                        continue;
                    }
                    let speed = leaf.endpoint.as_ref().and_then(|e| e.tokens_per_sec);
                    let too_slow = ask
                        .speed
                        .is_some_and(|wanted| speed.is_none_or(|speed| speed < wanted));
                    let fast = if ask.fast { fast_rank(&leaf.search) } else { 0 };
                    found_leaves.push(((too_slow, fast, m, p, t), model, provider, leaf));
                }
            }
        }
        found_models.sort_by_key(|(rank, _)| *rank);
        found_leaves.sort_by_key(|(rank, ..)| *rank);
        found_models
            .into_iter()
            .map(|(_, row)| row)
            .chain(
                found_leaves
                    .into_iter()
                    .map(|(_, model, provider, leaf)| TreeRow {
                        label: leaf_path(model, provider, leaf),
                        detail: joined(&[&leaf.facts, &provider.detail]),
                        leaf: Some(leaf.id.clone()),
                        opens: None,
                        model_id: leaf.id.clone(),
                        favorite: false,
                        loaded_in_vram: None,
                    }),
            )
            .collect()
    }
}

/// A search query, read once.
struct Ask {
    words: Vec<String>,
    /// The speed of `900 tok/s`.
    speed: Option<f64>,
    /// The query names a fast tier.
    fast: bool,
}

impl Ask {
    fn read(query: &str) -> Self {
        let raw: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let is_unit = |word: &String| SPEED_UNITS.contains(&word.as_str());
        let mut words = Vec::new();
        let mut speed = None;
        for (at, word) in raw.iter().enumerate() {
            if is_unit(word) || word == "tier" {
                continue;
            }
            let glued = SPEED_UNITS
                .iter()
                .find_map(|unit| word.strip_suffix(unit))
                .and_then(|number| number.parse::<f64>().ok());
            let number = glued.or_else(|| {
                raw.get(at + 1)
                    .filter(|next| is_unit(next))
                    .and_then(|_| word.parse::<f64>().ok())
            });
            match number {
                Some(number) => speed = Some(number),
                None => words.push(normalized(word)),
            }
        }
        let fast = speed.is_some()
            || words.iter().any(|word| {
                ["superfast", "ultrafast", "quick", "fast", "turbo"].contains(&word.as_str())
            });
        Self { words, speed, fast }
    }

    fn matches(&self, model: &str, leaf: &str) -> bool {
        self.words
            .iter()
            .all(|word| model.contains(word) || leaf.contains(word))
    }
}

fn leaf_path(model: &ModelNode, provider: &ProviderNode, leaf: &TierLeaf) -> String {
    let mut path = model.name.clone();
    if model.providers.len() > 1 {
        path.push_str(PATH_SEPARATOR);
        path.push_str(&provider.label);
    }
    if provider.tiers.len() > 1 {
        path.push_str(PATH_SEPARATOR);
        path.push_str(&leaf.label);
    }
    path
}

impl ProviderNode {
    fn row(&self, model: &ModelNode) -> TreeRow {
        let single = match self.tiers.as_slice() {
            [only] => Some(only),
            _ => None,
        };
        let detail = match single {
            Some(leaf) => joined(&[&leaf.facts, &self.detail]),
            None => joined(&[&format!("{} tiers", self.tiers.len()), &self.detail]),
        };
        TreeRow {
            label: self.label.clone(),
            detail,
            leaf: single.map(|leaf| leaf.id.clone()),
            opens: single.is_none().then(|| TreePath {
                model: model.token().to_owned(),
                provider: Some(self.token.clone()),
            }),
            model_id: single.map_or(&self.plain_id, |leaf| &leaf.id).clone(),
            favorite: false,
            loaded_in_vram: None,
        }
    }
}

impl ModelNode {
    /// The text a row inserts to open this node.
    pub fn token(&self) -> &str {
        self.tokens
            .first()
            .map_or(self.name.as_str(), String::as_str)
    }

    fn has_token(&self, token: &str) -> bool {
        self.tokens
            .iter()
            .any(|known| known.eq_ignore_ascii_case(token))
    }

    /// The leaf of a model with nothing to pick below it.
    pub fn single_leaf(&self) -> Option<&TierLeaf> {
        match self.providers.as_slice() {
            [only] => match only.tiers.as_slice() {
                [leaf] => Some(leaf),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn leaves(&self) -> impl Iterator<Item = &TierLeaf> {
        self.providers.iter().flat_map(|provider| &provider.tiers)
    }

    fn row(&self) -> TreeRow {
        const SHOWN: usize = 4;
        let single = self.single_leaf();
        let detail = match (single, self.providers.as_slice()) {
            (Some(leaf), _) => leaf.facts.clone(),
            (None, [only]) => joined(&[&format!("{} tiers", only.tiers.len()), &only.detail]),
            (None, providers) => {
                let names: Vec<&str> = providers
                    .iter()
                    .take(SHOWN)
                    .map(|provider| provider.short.as_str())
                    .collect();
                let rest = providers.len().saturating_sub(SHOWN);
                let more = if rest > 0 {
                    format!(" +{rest}")
                } else {
                    String::new()
                };
                format!("{} providers: {}{more}", providers.len(), names.join(", "))
            }
        };
        TreeRow {
            label: self.name.clone(),
            detail,
            leaf: single.map(|leaf| leaf.id.clone()),
            opens: single.is_none().then(|| TreePath {
                model: self.token().to_owned(),
                provider: None,
            }),
            model_id: single.map_or(&self.plain_id, |leaf| &leaf.id).clone(),
            favorite: self.favorite,
            loaded_in_vram: self.loaded_in_vram,
        }
    }
}

fn model_node(
    group: &[usize],
    entries: &[Entry<'_>],
    endpoints: &ModelEndpointCatalog,
    pins: &BTreeMap<&str, Vec<&str>>,
    shared_names: &HashSet<String>,
) -> ModelNode {
    let mut name = group_name(group, entries);
    if shared_names.contains(&normalized(&name))
        && let Some(entry) = members(group, entries).next()
        && !entry.slug.text.eq_ignore_ascii_case(&name)
    {
        name = format!("{name} ({})", entry.slug.text);
    }

    let mut providers: Vec<ProviderNode> = Vec::new();
    let mut upstreams: Vec<ProviderNode> = Vec::new();
    let mut fireworks: HashMap<&str, usize> = HashMap::new();
    for entry in members(group, entries) {
        if entry.slug.fireworks
            && let Some(provider) = entry.provider
        {
            let label = entry.slug.tier.unwrap_or(STANDARD_TIER);
            let leaf = TierLeaf {
                id: entry.id.to_owned(),
                label: label.to_owned(),
                endpoint: None,
                facts: entry.facts.clone(),
                search: normalized(&format!(
                    "{provider} {} {}",
                    entry.host.unwrap_or_default(),
                    tier_words(entry.slug.tier, None)
                )),
            };
            if let Some(node) = fireworks
                .get(provider)
                .and_then(|at| providers.get_mut(*at))
            {
                if entry.slug.tier.is_none() {
                    node.plain_id = entry.id.to_owned();
                    node.tiers.insert(0, leaf);
                } else {
                    node.tiers.push(leaf);
                }
                continue;
            }
            fireworks.insert(provider, providers.len());
            let mut node = direct_node(entry);
            node.tiers = vec![leaf];
            providers.push(node);
            continue;
        }

        let mut listed: Vec<ModelEndpoint> = endpoints
            .endpoints
            .get(entry.id)
            .cloned()
            .unwrap_or_default();
        for tag in pins.get(entry.id).into_iter().flatten() {
            if !listed.iter().any(|endpoint| endpoint.tag == *tag) {
                listed.push(ModelEndpoint {
                    tag: (*tag).to_owned(),
                    upstream: tag.split('/').next().unwrap_or(tag).to_owned(),
                    ..ModelEndpoint::default()
                });
            }
        }
        let mut node = direct_node(entry);
        match listed.as_slice() {
            [] => {}
            // The only endpoint is what the plain id already reaches.
            [only] if !pins.contains_key(entry.id) => {
                if let Some(leaf) = node.tiers.first_mut() {
                    leaf.facts = endpoint_facts(only);
                    leaf.search = format!(
                        "{} {}",
                        leaf.search,
                        normalized(&format!("{} {}", only.upstream, only.tag))
                    );
                    leaf.endpoint = Some(only.clone());
                }
            }
            _ => {
                node.detail = "picks the upstream".to_owned();
                upstreams.extend(upstream_nodes(entry, &listed));
            }
        }
        providers.push(node);
    }
    upstreams.sort_by_key(|node| node.short.to_lowercase());
    providers.extend(upstreams);
    tell_apart(&mut providers);

    let slugs: Vec<&str> = members(group, entries)
        .map(|entry| entry.slug.text.as_str())
        .collect();
    let mut tokens = vec![name.clone()];
    tokens.extend(members(group, entries).map(|entry| entry.name.to_owned()));
    ModelNode {
        search: normalized(&format!("{name} {}", slugs.join(" "))),
        tokens,
        plain_id: members(group, entries)
            .next()
            .map(|entry| entry.id.to_owned())
            .unwrap_or_default(),
        favorite: members(group, entries).any(|entry| entry.favorite),
        loaded_in_vram: members(group, entries)
            .filter_map(|entry| entry.loaded_in_vram)
            .reduce(|a, b| a || b),
        providers,
        name,
    }
}

/// The node of a catalog entry itself, with its one leaf.
fn direct_node(entry: &Entry<'_>) -> ProviderNode {
    let short = entry.provider.or(entry.host).unwrap_or(entry.id).to_owned();
    let label = match (entry.provider, entry.host) {
        (Some(provider), Some(host)) => format!("{provider} ({host})"),
        _ => short.clone(),
    };
    ProviderNode {
        label,
        detail: String::new(),
        token: short.clone(),
        plain_id: entry.id.to_owned(),
        tiers: vec![TierLeaf {
            id: entry.id.to_owned(),
            label: STANDARD_TIER.to_owned(),
            endpoint: None,
            facts: entry.facts.clone(),
            search: normalized(&format!("{short} {}", entry.host.unwrap_or_default())),
        }],
        short,
    }
}

fn upstream_nodes(entry: &Entry<'_>, listed: &[ModelEndpoint]) -> Vec<ProviderNode> {
    let via = entry.provider.or(entry.host).unwrap_or(entry.id);
    let mut by_upstream: IndexMap<&str, Vec<&ModelEndpoint>> = IndexMap::new();
    for endpoint in listed {
        let slug = endpoint.tag.split('/').next().unwrap_or(&endpoint.tag);
        by_upstream.entry(slug).or_default().push(endpoint);
    }
    by_upstream
        .into_iter()
        .map(|(slug, mut tiers)| {
            tiers.sort_by_key(|endpoint| {
                let variant = endpoint.variant();
                (
                    variant.is_some(),
                    fast_rank(variant.unwrap_or_default()),
                    endpoint.tag.clone(),
                )
            });
            let upstream = tiers
                .iter()
                .map(|endpoint| endpoint.upstream.as_str())
                .find(|name| !name.is_empty() && *name != slug)
                .unwrap_or(slug);
            ProviderNode {
                label: upstream.to_owned(),
                short: upstream.to_owned(),
                detail: format!("via {via}"),
                token: format!("{via}/{slug}"),
                plain_id: entry.id.to_owned(),
                tiers: tiers
                    .into_iter()
                    .map(|endpoint| TierLeaf {
                        id: pin_model(entry.id, &endpoint.tag),
                        label: endpoint.variant().unwrap_or(STANDARD_TIER).to_owned(),
                        facts: endpoint_facts(endpoint),
                        search: normalized(&format!(
                            "{via} {upstream} {} {} {}",
                            endpoint.tag,
                            tier_words(endpoint.variant(), endpoint.service_tier.as_deref()),
                            endpoint.quantization.as_deref().unwrap_or_default(),
                        )),
                        endpoint: Some(endpoint.clone()),
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Providers never read the same. The id tells apart what the label does not.
fn tell_apart(providers: &mut [ProviderNode]) {
    let clashes = |key: &dyn Fn(&ProviderNode) -> String| -> HashSet<String> {
        let mut seen = HashSet::new();
        providers
            .iter()
            .map(key)
            .filter(|text| !seen.insert(text.clone()))
            .collect()
    };
    let labels = clashes(&|node| format!("{} {}", node.label, node.detail));
    let tokens = clashes(&|node| node.token.to_lowercase());
    for node in providers {
        if labels.contains(&format!("{} {}", node.label, node.detail)) {
            node.label.clone_from(&node.plain_id);
        }
        if tokens.contains(&node.token.to_lowercase()) {
            node.token.clone_from(&node.plain_id);
        }
    }
}

/// Keep the tokens that open one node only. The first token is no catalog id,
/// because an id selects its own model.
fn assign_tokens(models: &mut [ModelNode], available: &IndexMap<acp::ModelId, acp::ModelInfo>) {
    let ids: HashSet<String> = available.keys().map(|id| id.0.to_lowercase()).collect();
    let mut uses: HashMap<String, usize> = HashMap::new();
    for model in models.iter() {
        let own: HashSet<String> = model.tokens.iter().map(|t| t.to_lowercase()).collect();
        for token in own {
            *uses.entry(token).or_default() += 1;
        }
    }
    for (at, model) in models.iter_mut().enumerate() {
        let mut seen = HashSet::new();
        let mut tokens: Vec<String> = std::mem::take(&mut model.tokens)
            .into_iter()
            .filter(|token| {
                let key = token.to_lowercase();
                !token.trim().is_empty() && uses.get(&key) == Some(&1) && seen.insert(key)
            })
            .collect();
        let free = |token: &str| !ids.contains(&token.to_lowercase());
        if let Some(first) = tokens.iter().position(|token| free(token)) {
            tokens.swap(0, first);
        } else {
            let mut own = format!("{} providers", model.name);
            if uses.contains_key(&own.to_lowercase()) || !free(&own) || !seen.insert(own.clone()) {
                own = format!("{own} {}", at + 1);
            }
            uses.insert(own.to_lowercase(), 1);
            tokens.insert(0, own);
        }
        model.tokens = tokens;
    }
}

#[cfg(test)]
#[path = "model_tree_tests.rs"]
mod tests;
