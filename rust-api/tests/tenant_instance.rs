use codetether_api::{
    instance_scaling::Plan,
    json::{self, Object, Value},
    tenant_instance::{self, Config, Routing, Scope},
};
fn object(v: &Value) -> &Object {
    if let Value::Object(o) = v {
        o
    } else {
        panic!("expected object")
    }
}
fn array(v: &Value) -> &Vec<Value> {
    if let Value::Array(a) = v {
        a
    } else {
        panic!("expected array")
    }
}
fn pod() -> Object {
    object(&json::parse(r#"{
 "serviceAccountName":"tenant-runtime",
 "securityContext":{"runAsNonRoot":true,"runAsUser":1000},
 "volumes":[{"name":"identity","secret":{"secretName":"tenant-identity"}}],
 "containers":[
 {"name":"a2a-server","image":"registry.example/native-api:tested","args":["--listen","127.0.0.1:8003"],
 "resources":{"limits":{"ephemeral-storage":"1Gi"}},
 "env":[{"name":"TENANT_ID","value":"wrong"},{"name":"USER_ID","valueFrom":{"secretKeyRef":{"name":"wrong","key":"wrong"}}},{"name":"DATABASE_URL","valueFrom":{"secretKeyRef":{"name":"database","key":"url"}}}],
 "volumeMounts":[{"name":"identity","mountPath":"/run/identity","readOnly":true}]},
 {"name":"gateway","image":"registry.example/gateway:tested","ports":[{"containerPort":8000}],"resources":{"limits":{"cpu":"100m"}}}]
}"#).unwrap()).clone()
}
fn scope() -> Scope<'static> {
    Scope {
        tenant: "tenant-id",
        user: "owner-id",
        slug: "example-org",
    }
}
fn config(pod: &Object) -> Config<'_> {
    Config {
        pod,
        domain: "example.test",
        port: 8000,
        routing: Routing::Gateway {
            name: "edge",
            namespace: "networking",
            section: "https",
        },
    }
}
#[test]
fn renders_gateway_resources_and_preserves_operator_pod_configuration() {
    let source = pod();
    for (tier, replicas, cpu, memory) in [
        (Plan::Free, 1, "200m", "256Mi"),
        (Plan::Pro, 1, "500m", "512Mi"),
        (Plan::Agency, 2, "1000m", "1Gi"),
        (Plan::Enterprise, 3, "2000m", "2Gi"),
    ] {
        let plan = tenant_instance::render(scope(), config(&source), tier).unwrap();
        assert_eq!(plan.namespace, "tenant-tenant-id");
        assert_eq!(plan.resources.len(), 4);
        let deployment = object(&plan.resources[1].body);
        let spec = object(&deployment["spec"]);
        assert_eq!(spec["replicas"], Value::from(replicas as u64));
        let template = object(&spec["template"]);
        let rendered = object(&template["spec"]);
        for key in ["securityContext", "serviceAccountName", "volumes"] {
            assert_eq!(rendered[key], source[key]);
        }
        let containers = array(&rendered["containers"]);
        let app = object(&containers[0]);
        assert_eq!(containers[1], array(&source["containers"])[1]);
        let limits = object(&object(&app["resources"])["limits"]);
        assert_eq!(limits["cpu"], Value::String(cpu.into()));
        assert_eq!(limits["memory"], Value::String(memory.into()));
        assert_eq!(limits["ephemeral-storage"], Value::String("1Gi".into()));
        let env = array(&app["env"]);
        assert_eq!(env.len(), 3);
        assert_eq!(
            env[0],
            array(&object(&array(&source["containers"])[0])["env"])[2]
        );
        assert_eq!(object(&env[1])["value"], Value::String("tenant-id".into()));
        assert_eq!(object(&env[2])["value"], Value::String("owner-id".into()));
        let labels = object(&object(&template["metadata"])["labels"]);
        for (k, v) in object(&object(&spec["selector"])["matchLabels"]).iter() {
            assert_eq!(labels.get(k), Some(v));
        }
        let route = object(&plan.resources[3].body);
        assert_eq!(
            route["apiVersion"],
            Value::String("gateway.networking.k8s.io/v1".into())
        );
        assert_eq!(route["kind"], Value::String("HTTPRoute".into()));
        let route_spec = object(&route["spec"]);
        let parent = object(&array(&route_spec["parentRefs"])[0]);
        assert_eq!(parent["namespace"], Value::String("networking".into()));
        assert_eq!(parent["sectionName"], Value::String("https".into()));
        let backend = object(&array(&object(&array(&route_spec["rules"])[0])["backendRefs"])[0]);
        assert_eq!(backend["name"], Value::String(plan.service.clone()));
        for r in &plan.resources {
            assert!(r.collection.starts_with("/api/") || r.collection.starts_with("/apis/"));
        }
    }
}
#[test]
fn ingress_is_explicit_and_long_slugs_do_not_overflow_resource_names() {
    let pod = pod();
    let slug = "a".repeat(63);
    let plan = tenant_instance::render(
        Scope {
            slug: &slug,
            ..scope()
        },
        Config {
            routing: Routing::Ingress {
                class: "nginx",
                issuer: "issuer",
            },
            ..config(&pod)
        },
        Plan::Free,
    )
    .unwrap();
    assert!(plan.namespace.len() <= 63);
    assert!(plan.service.len() <= 63);
    let ingress = object(&plan.resources[3].body);
    assert_eq!(
        ingress["apiVersion"],
        Value::String("networking.k8s.io/v1".into())
    );
    assert_eq!(ingress["kind"], Value::String("Ingress".into()));
    let spec = object(&ingress["spec"]);
    assert_eq!(spec["ingressClassName"], Value::String("nginx".into()));
    assert_eq!(
        array(&object(&array(&spec["tls"])[0])["hosts"])[0],
        Value::String(plan.hostname)
    );
}
#[test]
fn rejects_invalid_scope_routing_and_missing_or_duplicate_app() {
    let pod = pod();
    assert!(
        tenant_instance::render(
            Scope {
                tenant: "../escape",
                ..scope()
            },
            config(&pod),
            Plan::Free
        )
        .is_err()
    );
    assert!(
        tenant_instance::render(
            scope(),
            Config {
                port: 0,
                ..config(&pod)
            },
            Plan::Free
        )
        .is_err()
    );
    assert!(
        tenant_instance::render(
            scope(),
            Config {
                routing: Routing::Gateway {
                    name: "edge",
                    namespace: "../wrong",
                    section: "https"
                },
                ..config(&pod)
            },
            Plan::Free
        )
        .is_err()
    );
    let containers = array(&pod["containers"]);
    for bad in [
        vec![containers[1].clone()],
        vec![containers[0].clone(), containers[0].clone()],
    ] {
        let mut changed = pod.clone();
        changed.insert("containers".into(), Value::Array(bad));
        assert!(tenant_instance::render(scope(), config(&changed), Plan::Free).is_err());
    }
}
