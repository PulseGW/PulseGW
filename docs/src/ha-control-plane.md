# HA control plane

Enterprise E10: file-lease leader election, write forwarding, config backup/restore.

## Config

```yaml
admin:
  address: 0.0.0.0:9180
  ha:
    enabled: true
    lease_path: /var/run/pulsegw/cp.lease   # shared volume across CP replicas
    lease_ttl_secs: 10
    renew_secs: 3
    instance_id: cp-a                        # optional
    advertise_url: http://pulsegw-cp-0:9180  # peers forward writes here
```

Replicas share `lease_path` (ReadWriteMany / hostPath for lab). Holder renews every `renew_secs`. After TTL expiry, another replica steals the lease (failover typically &lt; `lease_ttl_secs`).

## Behavior

| Role | GET | Mutations |
|------|-----|-----------|
| Leader | local | local |
| Follower | local | HTTP forward to `advertise_url` of lease holder |
| No leader | local | **503** `no_cp_leader` + `Retry-After: 1` |

`GET /admin/ha` → `{ enabled, is_leader, instance_id, leader_url, lease_path }`.

## Backup / restore

```http
GET  /admin/config/backup
POST /admin/config/restore   # admin+; body = backup JSON
```

Backup includes version history (payloads redacted on export). Restore reloads history and installs the latest snapshot without inventing an extra draft.

## Helm notes

- Enable PDB (`podDisruptionBudget`) so rolling upgrades keep ≥1 CP ready.
- Mount a shared volume at `lease_path` for control-plane Deployment replicas.
- Prefer `advertise_url` = headless pod DNS or internal Service pointing at the elected leader (forwarding uses the lease URL, not Service LB sticky sessions).
