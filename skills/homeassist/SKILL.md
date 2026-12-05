---
name: homeassist
description: Use when querying or controlling Home Assistant — entities, services, templates, logs, automations and their traces, config entries, any websocket command. Also for pre-deploy YAML validation and post-deploy verification.
---

# homeassist CLI

Compiled Rust CLI for Home Assistant. Auto-detects Claude Code for compact output; interactive terminals get styled human output.

## Entity Operations

```bash
homeassist entities list --domain light              # By domain
homeassist entities list --state unavailable          # Exact state match
homeassist entities list --pattern "hvac.*power"     # Regex on id/name
homeassist entities list --pattern "kitchen"         # Regex on entity_id or friendly name
homeassist entities list --domain sensor --state on  # Combine filters
homeassist entities get sensor.kitchen_temperature   # Single entity detail
homeassist entities search "fountain"                # Search id + friendly_name
```

## Services

```bash
homeassist services list climate                     # Domain signatures
homeassist services call light.turn_on '{"entity_id":"light.kitchen"}'   # or --data '{...}'
homeassist services call light.turn_on --target '{"area_id":"kitchen"}'
```

## System Status & Monitoring

```bash
homeassist stats                           # System overview: version, entities, automations, errors
homeassist health                          # Connection + version
homeassist inspect                         # Unavailable/unknown audit, domain summary
homeassist logs errors --tail 10           # System log: [Nx, last <time>] per entry
homeassist logs errors --pattern "zigbee"  # Filter by regex
homeassist logs clear                      # Empty the system log (before a test run)
homeassist history get counter.x --hours 336 --changes   # One line per real change
homeassist diff --since 1                  # State changes in last hour
homeassist watch sensor.temp --timeout 60 --state 72  # Wait for state
```

## Config & Automation

```bash
homeassist config check                    # Validate HA config
homeassist config reload all               # Reload automations/scripts/scenes
homeassist automations list                # List with on/off status
homeassist automations trigger <id>
homeassist automations traces automation.x --last 5   # Why a run did what it did:
                                           # last_step, false_conditions, per-step vars
homeassist scripts traces script.x --run <run_id>     # One full trace
homeassist config entries list --domain zha           # entry_id, state, reason
homeassist config entries reload <entry_id>
homeassist config core get
homeassist config core set --latitude X --longitude Y   # --radius M optional
homeassist templates render "{{ states('sensor.temp') }}"
```

## Anything Else: websocket passthrough

Before writing a Python websocket script, use `ws`:

```bash
homeassist ws config_entries/subentries/list --data '{"entry_id":"..."}'
homeassist ws config/entity_registry/update --data '{"entity_id":"sensor.old","new_entity_id":"sensor.new"}'
```

Prints HA's `result`; a rejected command exits 1 with HA's error code.

## Deployment

```bash
homeassist verify --no-compact > snapshot.json                               # Baseline (must be JSON)
homeassist validate ./packages --check-entities --check-registry || exit 1  # Pre-deploy
homeassist verify --baseline snapshot.json                                   # Post-deploy
```

## Output Modes

Auto-detected: human (terminal), compact (Claude Code), JSON (piped).
Override: `--human`, `--compact`, `--no-compact`.

| Command | Compact format | Savings |
|---------|---------------|---------|
| `stats` | `sys\tv...\tent\ttotal:N\tunavail:N...` (2-3 lines) | ~80% |
| `entities list/search` | TSV: `entity_id\tstate` (capped at 50, `--limit N`) | ~67% |
| `entities get` | Single-line JSON, no context | ~45% |
| `services list <domain>` | `domain.svc(params)` | ~99% |

## Filter Strategy

1. **Domain known?** `--domain sensor`
2. **State known?** `--state unavailable` (exact, not substring)
3. **Keyword?** `search "fountain"`
4. **Regex?** `--pattern "hvac.*power"`
5. **Exact entity?** `get sensor.xyz`

## Pitfalls

- `--pattern unavailable` matches "available" — use `--state unavailable`
- `services list` without domain gives domain names only, not signatures
- Need attributes in list? Add `--no-compact`
- `last_changed` resets on HA restart for restored entities; use `history get --changes` to find when something really changed
- `services call` answers `success` with `result: []` for a typo'd entity_id; homeassist warns on stderr
- Entity lists default to 50 items in compact mode; use `--limit 0` for unlimited or `--limit N`
