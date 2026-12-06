//! The production profiles must unwind. The recovery boundaries (chunk
//! generation, fs-writer jobs, the tick loop's fault save) are dead code under
//! `panic = "abort"`, which is how the audit found them (Gemini §4.3).

#[test]
fn release_and_dist_profiles_unwind() {
    let manifest = include_str!("../../../Cargo.toml");
    for header in ["[profile.release]", "[profile.dist]"] {
        let section = manifest
            .split(header)
            .nth(1)
            .and_then(|rest| rest.split("\n[").next())
            .unwrap_or_else(|| panic!("{header} is missing from Cargo.toml"));
        assert!(section.contains("panic = \"unwind\""), "{header} must set panic = \"unwind\"");
        assert!(!section.contains("panic = \"abort\""), "{header} must not abort on panic");
    }
}
