# Native task routing

The Rust control plane applies `routing::Config::select` when preparing user
tasks and scheduled work. Routing chooses model/personality metadata and required
worker capabilities; workspace authorization and durable admission are separate
checks. A routing decision alone does not authorize execution.

The policy preserves explicit model selection, personality mappings, complexity
tiers, and runtime requirements. Build/review and other persistent task classes
retain the `persistent` capability requirement alongside caller capabilities.
Clone tasks can bootstrap a workspace without pre-existing local ownership;
worker identity, targeting and authorization checks still apply.

Configuration is loaded from these existing settings:

| Setting | Purpose |
| --- | --- |
| `A2A_ROUTING_AUTO_MODEL` | Enable automatic tier-model selection; disabled by default |
| `A2A_ROUTING_MODEL_FAST` | Model reference for the fast tier |
| `A2A_ROUTING_MODEL_BALANCED` | Model reference for the balanced tier |
| `A2A_ROUTING_MODEL_HEAVY` | Model reference for the heavy tier |
| `A2A_PERSONALITY_MODEL_MAP` | JSON object mapping personality names to model references |
| `A2A_PERSONALITY_AGENT_MAP` | JSON object mapping personality names to target agent names |
| `A2A_ROUTING_QUICK_MAX_SCORE` | Maximum quick-complexity score; default `1` |
| `A2A_ROUTING_DEEP_MIN_SCORE` | Minimum deep-complexity score; default `6` |

Model references accept provider/model and provider:model notation. A reasoning
suffix after the model name is preserved when converting between those forms.
The bundled legacy model aliases are compatibility data, not a claim about
current provider availability.

Run the native regression suites from the repository root:

```sh
cargo test --manifest-path rust-api/Cargo.toml --locked --offline \
  --test routing --test routing_selection --test routing_config --test worker_routing
```

These retain the historical Python compatibility fixtures for scoring, complete
routing decisions, configuration, model normalization, and worker eligibility.
They replace the removed `task_orchestration.py` and `task_routing.py` helpers
and the Python orchestration tests. They require neither Python nor a provider
connection and do not prove live dispatch or provider availability.
