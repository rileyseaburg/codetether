use codetether_api::{
    cron::{self, Action, Cluster, ClusterError, Config, Driver, Job, ReconcileError, Runtime},
    json::Value,
};
struct Fake {
    ready: bool,
    namespace: Result<(), ClusterError>,
    read: Result<(), ClusterError>,
    patch: Result<(), ClusterError>,
    create: Result<(), ClusterError>,
    delete: Result<(), ClusterError>,
    calls: Vec<&'static str>,
}
impl Default for Fake {
    fn default() -> Self {
        Self {
            ready: true,
            namespace: Ok(()),
            read: Ok(()),
            patch: Ok(()),
            create: Ok(()),
            delete: Ok(()),
            calls: vec![],
        }
    }
}
impl Fake {
    fn check(&self, ns: &str, name: &str) {
        assert_eq!(ns, "tenant-ns");
        assert_eq!(name, cron::resource_name("job"));
    }
    fn body(&self, ns: &str, body: &Value) {
        assert_eq!(ns, "tenant-ns");
        let Value::Object(body) = body else { panic!() };
        let Value::Object(metadata) = &body["metadata"] else {
            panic!()
        };
        assert_eq!(metadata["namespace"], Value::String(ns.into()));
        assert_eq!(metadata["name"], Value::String(cron::resource_name("job")));
    }
}
impl Cluster for Fake {
    fn ready(&self) -> bool {
        self.ready
    }
    fn namespace_exists(&mut self, ns: &str) -> Result<(), ClusterError> {
        assert_eq!(ns, "tenant-ns");
        self.calls.push("namespace");
        self.namespace
    }
    fn cronjob_exists(&mut self, ns: &str, name: &str) -> Result<(), ClusterError> {
        self.check(ns, name);
        self.calls.push("read");
        self.read
    }
    fn patch(&mut self, ns: &str, name: &str, body: &Value) -> Result<(), ClusterError> {
        self.check(ns, name);
        self.body(ns, body);
        self.calls.push("patch");
        self.patch
    }
    fn create(&mut self, ns: &str, body: &Value) -> Result<(), ClusterError> {
        self.body(ns, body);
        self.calls.push("create");
        self.create
    }
    fn delete(&mut self, ns: &str, name: &str) -> Result<(), ClusterError> {
        self.check(ns, name);
        self.calls.push("delete");
        self.delete
    }
}
fn runtime() -> Runtime {
    Runtime::from_lookup("default", true, |_| None)
}
fn run(runtime: &Runtime, fake: &mut Fake) -> Result<cron::Reconciled, ReconcileError> {
    let config =
        Config::from_lookup(|key| (key == "CRON_INTERNAL_TOKEN").then(|| "test-token".into()))
            .unwrap();
    cron::reconcile(
        runtime,
        &config,
        Job {
            id: "job",
            expression: "* * * * *",
            timezone: Some("UTC"),
            enabled: true,
            tenant: Some("tenant"),
            namespace: "tenant-ns",
        },
        fake,
    )
}
#[test]
fn existing_missing_and_disappearing_resources_follow_legacy_sequence() {
    for (read, patch, action, expected) in [
        (
            Ok(()),
            Ok(()),
            Action::Updated,
            vec!["namespace", "read", "patch"],
        ),
        (
            Err(ClusterError::NotFound),
            Ok(()),
            Action::Created,
            vec!["namespace", "read", "create"],
        ),
        (
            Ok(()),
            Err(ClusterError::NotFound),
            Action::Created,
            vec!["namespace", "read", "patch", "create"],
        ),
    ] {
        let mut fake = Fake {
            read,
            patch,
            ..Fake::default()
        };
        let result = run(&runtime(), &mut fake).unwrap();
        assert_eq!(result.action, action);
        assert_eq!(result.namespace, "tenant-ns");
        assert_eq!(fake.calls, expected);
    }
}
#[test]
fn failures_do_not_create_or_retry_uncertain_mutations() {
    for error in [
        ClusterError::Forbidden,
        ClusterError::Conflict,
        ClusterError::Unavailable,
        ClusterError::OutcomeUnknown,
    ] {
        for stage in ["namespace", "read", "patch", "create"] {
            let mut fake = Fake::default();
            let expected = match stage {
                "namespace" => {
                    fake.namespace = Err(error);
                    vec!["namespace"]
                }
                "read" => {
                    fake.read = Err(error);
                    vec!["namespace", "read"]
                }
                "patch" => {
                    fake.patch = Err(error);
                    vec!["namespace", "read", "patch"]
                }
                _ => {
                    fake.read = Err(ClusterError::NotFound);
                    fake.create = Err(error);
                    vec!["namespace", "read", "create"]
                }
            };
            assert_eq!(
                run(&runtime(), &mut fake),
                Err(ReconcileError::Cluster(error))
            );
            assert_eq!(fake.calls, expected);
        }
    }
}
#[test]
fn inactive_backend_has_no_cluster_side_effects() {
    for driver in [Driver::App, Driver::Disabled, Driver::Knative] {
        let mut runtime = runtime();
        runtime.driver = driver;
        let mut fake = Fake {
            ready: false,
            ..Fake::default()
        };
        assert_eq!(run(&runtime, &mut fake), Err(ReconcileError::Inactive));
        assert_eq!(
            cron::delete(&runtime, "job", "tenant-ns", &mut fake),
            Ok(false)
        );
        assert!(fake.calls.is_empty());
    }
}
#[test]
fn deleting_absent_resource_succeeds_but_unknown_outcome_is_not_retried() {
    for result in [
        Ok(()),
        Err(ClusterError::NotFound),
        Err(ClusterError::Forbidden),
        Err(ClusterError::OutcomeUnknown),
    ] {
        let mut fake = Fake {
            delete: result,
            ..Fake::default()
        };
        let expected = match result {
            Ok(()) | Err(ClusterError::NotFound) => Ok(true),
            Err(e) => Err(ReconcileError::Cluster(e)),
        };
        assert_eq!(
            cron::delete(&runtime(), "job", "tenant-ns", &mut fake),
            expected
        );
        assert_eq!(fake.calls, ["delete"]);
    }
}
