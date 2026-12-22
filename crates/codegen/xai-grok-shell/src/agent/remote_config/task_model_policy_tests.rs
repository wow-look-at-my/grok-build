use super::*;

fn snapshot(families: &[Option<&str>]) -> TaskModelCatalogSnapshot {
    TaskModelCatalogSnapshot {
        eligible: families
            .iter()
            .enumerate()
            .map(|(index, family)| EligibleTaskModel {
                id: format!("model-{index}"),
                model_family: family.map(str::to_owned),
            })
            .collect(),
        authority: CatalogAuthority::Complete,
    }
}

#[test]
fn the_setting_alone_decides_the_selection_for_every_catalog() {
    let mut provisional = snapshot(&[Some("xai")]);
    provisional.authority = CatalogAuthority::Provisional;
    let catalogs = [
        snapshot(&[Some("xai"), Some("xai")]),
        snapshot(&[Some("xai"), Some("anthropic")]),
        snapshot(&[Some("anthropic")]),
        snapshot(&[Some("xai"), None]),
        snapshot(&[]),
        provisional,
    ];
    for catalog in catalogs {
        assert_eq!(
            TaskModelSelection::Inherited,
            resolve_presentation(true, catalog.clone()).selection,
            "on must hide the model argument for {catalog:?}"
        );
        assert_eq!(
            TaskModelSelection::Selectable,
            resolve_presentation(false, catalog.clone()).selection,
            "off must offer the model argument for {catalog:?}"
        );
    }
}
