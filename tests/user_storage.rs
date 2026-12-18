use ablage::engine::Core;
use ablage::model::{random_token, Document, Library, Settings, Status, Version};
use std::fs;
use std::path::PathBuf;

struct TestArchive(PathBuf);

impl TestArchive {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("ablage-{}", random_token(12)));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, path: &str, content: &str) -> PathBuf {
        let file = self.0.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        file
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.0.join(path)).unwrap()
    }

    fn settings(&self) -> Settings {
        Settings {
            storage_dir: self.0.to_string_lossy().into(),
            filing_enabled: true,
            filing_template: "{korrespondent}/{titel}".into(),
            ..Default::default()
        }
    }
}

impl Drop for TestArchive {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn uploads_filing_versions_and_trash_stay_in_the_owner_folder() {
    let archive = TestArchive::new();
    let mut core = Core::new(archive.settings());
    let source = archive.write("upload/rechnung.pdf", "erste Fassung");
    let id = core.import_as(&source, false, Some("Anna")).unwrap();
    let anna = "_benutzer/konto-anna/";
    assert!(core.lib.doc(id).unwrap().file.starts_with(&format!("{anna}_eingang/")));

    archive.write("upload/rechnung.pdf", "zweite Fassung");
    let new = core.import_as(&source, false, Some("ANNA")).unwrap();
    archive.write("upload/rechnung.pdf", "anderer Besitzer");
    let other = core.import_as(&source, false, Some("../Anna")).unwrap();
    assert!(core.lib.doc(other).unwrap().file.starts_with("_benutzer/konto-%2e%2e%2fanna/"));
    core.merge_version(new, id).unwrap();

    let doc = core.lib.doc_mut(id).unwrap();
    doc.correspondent = "Versicherung".into();
    doc.title = "Rechnung".into();
    doc.private = true;
    doc.shared_with = vec!["Bob".into()];
    assert!(doc.visible_to(Some("Bob")));
    core.refile(id);
    let doc = core.lib.doc(id).unwrap();
    assert_eq!(doc.file, format!("{anna}Versicherung/Rechnung.pdf"));
    assert_eq!(archive.read(&doc.file), "zweite Fassung");
    assert!(doc.versions[0].file.starts_with(&format!("{anna}.versionen/")));
    assert_eq!(archive.read(&doc.versions[0].file), "erste Fassung");

    core.restore_version(id, 0).unwrap();
    let doc = core.lib.doc(id).unwrap();
    assert!(doc.file.starts_with(&format!("{anna}_eingang/")));
    assert_eq!(archive.read(&doc.file), "erste Fassung");
    core.delete(id);
    assert!(core.lib.trash[0].file.starts_with(&format!("{anna}_papierkorb/")));
    core.restore(id).unwrap();
    let separate = core.split_version(id).unwrap();
    assert!(core.lib.doc(separate).unwrap().file.starts_with(anna));
    assert_eq!(archive.read(&core.lib.doc(id).unwrap().file), "zweite Fassung");
}

#[test]
fn existing_files_are_migrated_without_overwriting_other_files() {
    let archive = TestArchive::new();
    let old = "Versicherung/Rechnung.pdf";
    let version = ".versionen/1/1_Rechnung.pdf";
    let deleted = "_papierkorb/2_Rechnung.pdf";
    let shared = "_eingang/3_Rechnung.pdf";
    let conflict = "_benutzer/konto-anna/Versicherung/Rechnung.pdf";
    for (path, content) in [(old, "aktuell"), (version, "früher"), (deleted, "gelöscht"), (shared, "gemeinsam"), (conflict, "belegt")] {
        archive.write(path, content);
    }
    let lib = Library {
        documents: vec![
            Document {
                id: 1,
                file: old.into(),
                owner: "Anna".into(),
                status: Status::Done,
                versions: vec![Version { file: version.into(), ..Default::default() }],
                ..Default::default()
            },
            Document { id: 3, file: shared.into(), ..Default::default() },
        ],
        trash: vec![Document { id: 2, file: deleted.into(), owner: "Bob".into(), ..Default::default() }],
        ..Default::default()
    };
    lib.save(&archive.0).unwrap();

    let mut core = Core::new(archive.settings());
    let doc = core.lib.doc(1).unwrap();
    assert_eq!(doc.file, "_benutzer/konto-anna/Versicherung/Rechnung (2).pdf");
    assert_eq!(archive.read(&doc.file), "aktuell");
    assert_eq!(archive.read(&doc.versions[0].file), "früher");
    assert_eq!(archive.read(conflict), "belegt");
    assert_eq!(archive.read(&core.lib.trash[0].file), "gelöscht");
    assert!(core.lib.trash[0].file.starts_with("_benutzer/konto-bob/_papierkorb/"));
    assert_eq!(core.lib.doc(3).unwrap().file, shared);
    assert!([old, version, deleted].iter().all(|p| !archive.0.join(p).exists()));

    core.lib.doc_mut(1).unwrap().owner = "Bob".into();
    core.save();
    let reloaded = Core::new(archive.settings());
    let doc = reloaded.lib.doc(1).unwrap();
    assert!(doc.file.starts_with("_benutzer/konto-bob/Versicherung/"));
    assert!(doc.versions[0].file.starts_with("_benutzer/konto-bob/.versionen/"));
    assert_eq!(archive.read(&doc.file), "aktuell");
}

#[test]
fn migration_keeps_original_when_saving_the_catalogue_fails() {
    let archive = TestArchive::new();
    let old = "_eingang/1_Rechnung.pdf";
    archive.write(old, "Original");
    let lib = Library {
        documents: vec![Document { id: 1, file: old.into(), owner: "Anna".into(), ..Default::default() }],
        ..Default::default()
    };
    lib.save(&archive.0).unwrap();
    fs::create_dir(archive.0.join("bibliothek.json.tmp")).unwrap();

    let core = Core::new(archive.settings());
    assert_eq!(core.lib.doc(1).unwrap().file, old);
    assert_eq!(archive.read(old), "Original");
    assert!(!archive.0.join("_benutzer/konto-anna").join(old).exists());
}
