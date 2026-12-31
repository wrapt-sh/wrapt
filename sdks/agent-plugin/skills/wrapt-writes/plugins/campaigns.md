# Campaigns: writes

The rules of the `wrapt-writes` skill hold for every call here.

| Tool                       | What to send                                                                                                                                                                                                                                                                      |
| -------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `campaigns.create`         | A draft (`name` and descriptive fields) or one `plan` object, which is always a proposal. See the `campaigns-plan` skill; a goal needs `product:read`.                                                                                                                            |
| `campaigns.update`         | `key`, `version` and fields. Descriptive fields apply; owner, dates, budget and goal become a proposal. `campaigns.launch`, `campaigns.stop` and `campaigns.record_spend` are always proposed.                                                                                    |
| `campaigns.add_task`       | `key` and `tasks` (1 to 20, `mode: "suggest"`, optional `description`); also `campaigns.create_link` with `links`, `campaigns.link_lead` and `campaigns.unlink_lead` (`person_key`, evidence or `retract_reason`), `campaigns.record_readout` (`window`, `text`, an agent draft). |
| `campaigns.upsert_partner` | `key` and either `partner_id` with `version` (patch fields, move the stage) or `person_key` / `new_person` with `outlet` (create). Also `campaigns.log_feedback` (`partner_id` with `quote`, or `feedback_id` with `route` `task` or `product`). A Loop cannot create CRM people. |
| `campaigns.propose_access` | `key`, `partner_id`, `version` and `access` (`kind`, `granted_at`, optional `length_days`, `workspace`, `note`, `expires_at`). Always a proposal for a person to approve in the browser; a second one while one is open is 409. Read partners with `campaigns.partners`.          |

See the `campaigns-plan` skill for a whole campaign plan.

```sh
wrapt campaigns add-task MC-4 --title 'Fictional landing page copy' --mode suggest --idempotency-key th14-mc-1
```
