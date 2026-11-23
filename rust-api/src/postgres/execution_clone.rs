//! Typed clone inputs. User submissions cannot claim trusted workflow provenance.
use crate::json::{Object, Value};

pub(super) fn enrich(
    body: &Object,
    agent: &str,
    workspace: &str,
    metadata: &mut Object,
) -> Result<(), ()> {
    if agent != "clone_repo" {
        return if body.contains_key("git_url") || body.contains_key("git_branch") {
            Err(())
        } else {
            Ok(())
        };
    }
    let Some(Value::String(url)) = body.get("git_url") else {
        return Err(());
    };
    let (host, path) = url
        .strip_prefix("https://")
        .and_then(|v| v.split_once('/'))
        .ok_or(())?;
    if url.len() > 4096
        || !crate::object_storage::authority(host)
        || path.is_empty()
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.~/".contains(&b))
        || path
            .split('/')
            .any(|s| s.is_empty() || matches!(s, "." | ".."))
    {
        return Err(());
    }
    metadata.insert("workspace_id".into(), Value::String(workspace.into()));
    metadata.insert("git_url".into(), Value::String(url.clone()));
    if let Some(branch) = body.get("git_branch") {
        match branch {
            Value::Null => (),
            Value::String(branch) => {
                crate::github::checkout::branch(branch).map_err(|_| ())?;
                metadata.insert("git_branch".into(), Value::String(branch.clone()));
            }
            _ => return Err(()),
        }
    }
    metadata.insert(
        "required_capabilities".into(),
        Value::Array(vec![
            Value::String("persistent".into()),
            Value::String("git-clone".into()),
        ]),
    );
    if !metadata.contains_key("deadline_seconds") {
        metadata.insert("deadline_seconds".into(), Value::from(604800u64));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clone_fields_are_bounded_and_do_not_accept_credential_urls() {
        for url in [
            "http://forge.test/a/b",
            "https://token@forge.test/a/b",
            "https://forge.test/a/b?token=x",
            "https://forge.test/a/../b",
            "https://forge.test/a/%2e/b",
            "https://forge.test/",
        ] {
            let body = Object::from([("git_url".into(), Value::String(url.into()))]);
            assert!(
                enrich(&body, "clone_repo", "workspace-fixture", &mut Object::new()).is_err(),
                "{url}"
            );
        }
        let mut body = Object::from([
            (
                "git_url".into(),
                Value::String("https://forge.test:3000/owner/repo.git".into()),
            ),
            ("git_branch".into(), Value::String("feature/work".into())),
        ]);
        let mut metadata = Object::new();
        enrich(&body, "clone_repo", "workspace-fixture", &mut metadata).unwrap();
        assert_eq!(metadata["git_branch"], Value::String("feature/work".into()));
        assert_eq!(metadata["deadline_seconds"], Value::from(604800u64));
        assert!(enrich(&body, "build", "workspace-fixture", &mut Object::new()).is_err());
        body.insert(
            "git_branch".into(),
            Value::String("--upload-pack=bad".into()),
        );
        assert!(enrich(&body, "clone_repo", "workspace-fixture", &mut Object::new()).is_err());
        body.remove("git_branch");
        metadata.insert("deadline_seconds".into(), Value::from(60u64));
        enrich(&body, "clone_repo", "workspace-fixture", &mut metadata).unwrap();
        assert_eq!(metadata["deadline_seconds"], Value::from(60u64));
    }
}
