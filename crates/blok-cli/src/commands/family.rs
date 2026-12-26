//! `blokctl check`'s view of the catalog node standard and family interfaces (ADR 0045).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use blok_domain::{Problem, implements_problems, standard_findings};
use blok_registry::released_block_errors;

use crate::commands::check::Report;
use crate::project::{BlokProjectConfig, IsolationMode, LoadedProject};

/// Interfaces as errors (a node that claims one it does not fit, a provider that does not
/// implement its interface, a step naming an interface no provider serves), and the standard's
/// error rules as warnings under blok.json `standard` (`warn` by default, `strict`, `off`).
pub(crate) fn family_report(project_dir: &Path, loaded: &LoadedProject, report: &mut Report) {
    let project = BlokProjectConfig::load(project_dir).ok();
    let providers = project
        .as_ref()
        .map(|p| p.providers.clone())
        .unwrap_or_default();
    let found = interface_problems(loaded, &providers);
    let hint = "Fit the node to the interface, or take \"implements\" out.";
    report.errors("interface", hint, found);
    let mode = project.and_then(|p| p.standard).unwrap_or_default();
    if mode == IsolationMode::Off {
        return;
    }
    let found = own_findings(loaded);
    let head = format!(
        "\nStandard: {} warning(s) on nodes with a connection (ADR 0045): common error codes or \
         ones prefixed with the provider, outages retryable; blok.json \"standard\": \"strict\" \
         makes these errors.\n",
        found.len()
    );
    let hint = "Rename the error in the contract and in the handler.";
    let found = found
        .into_iter()
        .map(|line| Problem::new("standard", hint, line))
        .collect();
    report.findings(mode == IsolationMode::Strict, &head, found);
}

/// The standard's findings on codes the project can change: one an official block's node was
/// released with keeps its name (ADR 0044), so a warning on it would ask for nothing (BLOK-398).
fn own_findings(loaded: &LoadedProject) -> Vec<String> {
    let released = released_block_errors();
    let none = BTreeSet::new();
    loaded
        .contracts
        .values()
        .flat_map(|c| standard_findings(c, released.get(&c.id).unwrap_or(&none)))
        .collect()
}

fn interface_problems(loaded: &LoadedProject, providers: &BTreeMap<String, String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut implementers: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for contract in loaded.contracts.values() {
        let Some(of) = contract.implements.as_deref() else {
            continue;
        };
        implementers.entry(of).or_default().push(&contract.id);
        match loaded.interfaces.get(of) {
            Some(interface) => out.extend(implements_problems(contract, interface)),
            None => out.push(format!(
                "{} implements \"{of}\", which is not a known interface (the core's, or the project's interfaces/<family>/<verb>@N.json).",
                contract.id
            )),
        }
    }
    for (of, provider) in providers {
        if !loaded.interfaces.contains_key(of) {
            out.push(format!(
                "blok.json providers: \"{of}\" is not a known interface."
            ));
        } else if !implementers
            .get(of.as_str())
            .is_some_and(|ids| ids.contains(&provider.as_str()))
        {
            out.push(format!(
                "blok.json providers: \"{of}\" points at \"{provider}\", which is not a node of this project that implements it.{}",
                listed(implementers.get(of.as_str()))
            ));
        }
    }
    for (id, wf) in &loaded.workflows {
        let mut wf = wf.clone();
        let mut named = Vec::new();
        blok_domain::family::for_each_node_mut(&mut wf.steps, &mut |node| {
            if loaded.interfaces.contains_key(node.as_str())
                && !loaded.contracts.contains_key(node.as_str())
            {
                named.push(node.clone());
            }
        });
        named.dedup();
        for of in named {
            out.push(format!(
                "{id}: a step names the interface \"{of}\" and blok.json \"providers\" picks no node for it (interface_without_provider). Add \"providers\": {{ \"{of}\": \"<node id>\" }}.{}",
                listed(implementers.get(of.as_str()))
            ));
        }
    }
    out
}

fn listed(ids: Option<&Vec<&str>>) -> String {
    match ids {
        Some(ids) if !ids.is_empty() => {
            format!(" Nodes here that implement it: {}.", ids.join(", "))
        }
        _ => {
            " No node here implements it yet: `blokctl catalog search` finds a connector that does."
                .to_owned()
        }
    }
}
