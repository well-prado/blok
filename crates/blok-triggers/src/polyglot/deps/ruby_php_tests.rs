use std::collections::BTreeSet;

use super::*;

#[test]
fn ruby_names_and_requirements() {
    assert!(ruby::RUBY.accepts_name("mustermann"));
    assert!(ruby::RUBY.accepts_name("aws-sdk-s3"));
    assert!(!ruby::RUBY.accepts_name("nesbot/carbon"));
    assert!(ruby::RUBY.check_version("rack", "~> 3.0").is_ok());
    assert!(ruby::RUBY.check_version("rack", ">= 1.2, < 2").is_ok());
    assert!(ruby::RUBY.check_version("rack", "3.1.0").is_ok());
    assert!(ruby::RUBY.check_version("rack", "^3").is_err());
}

#[test]
fn php_names_and_constraints() {
    assert!(php::PHP.accepts_name("nesbot/carbon"));
    assert!(!php::PHP.accepts_name("carbon"));
    assert!(!php::PHP.accepts_name("Nesbot/Carbon"));
    assert!(
        php::PHP
            .check_version("nesbot/carbon", "^3.8 || ^4")
            .is_ok()
    );
    assert!(php::PHP.check_version("nesbot/carbon", " ").is_err());
}

#[test]
fn the_gemfile_lists_each_requirement() {
    let dir = std::env::temp_dir().join(format!("blok-deps-gemfile-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let wanted = [Wanted {
        name: "rack".into(),
        version: ">= 1.2, < 2".into(),
        node_id: "a".into(),
    }];
    let gemfile = ruby::gemfile(&wanted);
    assert!(
        gemfile.contains("gem \"rack\", \">= 1.2\", \"< 2\"\n"),
        "{gemfile}"
    );
    php::PHP
        .write_manifest(
            &dir,
            &[Wanted {
                name: "nesbot/carbon".into(),
                version: "^3.8".into(),
                node_id: "c".into(),
            }],
        )
        .unwrap();
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("composer.json")).unwrap()).unwrap();
    assert_eq!(manifest["require"]["nesbot/carbon"], "^3.8");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_php_extension_the_runtime_lacks_is_named_with_its_package() {
    let lock = r#"{"packages":[
        {"name":"nesbot/carbon","require":{"php":"^8.1","ext-json":"*"}},
        {"name":"acme/gd-thing","require":{"ext-gd":"*"}}
    ],"platform":{"ext-intl":"*"}}"#;
    let loaded: BTreeSet<String> = ["json", "core"].map(String::from).into();
    let missing = php::missing_extensions(lock, &loaded);
    assert_eq!(
        missing.into_iter().collect::<Vec<_>>(),
        [
            ("gd".to_owned(), "acme/gd-thing".to_owned()),
            ("intl".to_owned(), "the project".to_owned())
        ]
    );
}
