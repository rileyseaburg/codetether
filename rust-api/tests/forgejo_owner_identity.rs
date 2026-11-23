use codetether_api::forgejo::owner_identity::identities;
#[test]
fn matches_python_uuid5_and_workflow_identifiers() {
    for (repo,number,head,task,workflow) in [
        ("owner/repo",9,"1234567890123456789012345678901234567890","a8ece218-150e-5643-b05e-cf0534e5007e","forgejo-review-a8187771881126a38b5b7e8b9c382553b71885c3"),
        ("équipe/安全",12,"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","7d7a291b-efe1-5ac8-bc6c-44f2d5aaef29","forgejo-review-27e533b4c29e7aafc61e50cb6c626d4a20c65937"),
        ("owner/repo",1,"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA","3fbe0e5d-1ffb-5dfa-8ab4-3e2af3650a1f","forgejo-review-30d77ab9fb19967ba9577a422c908741b17a45e1"),
    ] {
        assert_eq!(identities(repo,number,head).unwrap(),(task.into(),workflow.into()));
    }
}
#[test]
fn invalid_binding_has_no_identity() {
    for (repo,number,head) in [("owner/repo",0,"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),("repo",1,"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),("owner/repo",1,"bad")] {
        assert!(identities(repo,number,head).is_err());
    }
}
