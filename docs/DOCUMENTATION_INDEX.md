# WayExpand Documentation Index

Complete guide to all WayExpand documentation, organized by use case and audience.

For contributors, see [BENCHMARKS.md](BENCHMARKS.md) for recorded and proposed
performance measurements and [SUBSYSTEM_CONTRACTS.md](SUBSYSTEM_CONTRACTS.md)
for the guarantees that backend and cross-thread changes must preserve.

## Quick Navigation by Use Case

### I want to install WayExpand
→ Start with [GETTING_STARTED.md](GETTING_STARTED.md)
- Installation instructions for your desktop
- First snippet walkthrough
- Links to advanced guides

### Something isn't working
→ See [TROUBLESHOOTING.md](TROUBLESHOOTING.md)
- Common issues and solutions
- Compositor-specific guidance
- Debugging tips

### I'm switching from Espanso
→ Read [MIGRATION_FROM_ESPANSO.md](MIGRATION_FROM_ESPANSO.md)
- Automatic config import
- Feature comparison
- Side-by-side examples

### I need to manage WayExpand on servers/multiple machines
→ Read [FOR_SYSADMINS.md](FOR_SYSADMINS.md)
- Deployment models
- Adaptable sysadmin snippet templates
- Fleet management at scale
- Health checks and monitoring

### I need a practical sysadmin first task
→ Follow the [HTTP 503 incident triage walkthrough](HTTP503_WALKTHROUGH.md)
- Install and inspect the reviewed operations pack
- Declare the local or remote session and expected host
- Generate, validate, preview, and copy read-only diagnostics

### I want to generate infrastructure files or run an approved action
→ Read [SAFE_WORKFLOWS.md](SAFE_WORKFLOWS.md)
- Explicit insert, reviewed file generation, and broker action modes
- Validator, destination diff, approval, and mandatory audit requirements

### I'm deploying to my organization
→ Start with [FLEET_CONFIG.md](FLEET_CONFIG.md)
- Multi-layer configuration
- Policy enforcement
- Then see [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) for policy details
- And [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md) or [PUPPET_INTEGRATION.md](PUPPET_INTEGRATION.md) for automation

### I want to handle sensitive data safely
→ Start with [THREAT_MODEL.md](../THREAT_MODEL.md)
- Concise protected / partial / out-of-scope security summary
- Backend privacy tradeoffs

Then see [SECRET_MANAGEMENT.md](SECRET_MANAGEMENT.md)
- Security best practices
- Pattern recommendations
- Integration with secret stores

### I want to understand the security model
→ Start with [THREAT_MODEL.md](../THREAT_MODEL.md)
- One-page threat table
- Command and backend security boundaries
- Links to detailed security docs

Then see [SECURITY.md](../SECURITY.md)
- Vulnerability reporting
- Detailed daemon, config, evdev, command, and socket model

### I want to understand what's supported on my desktop
→ Check [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md)
- Feature status per desktop
- Known limitations
- Promotion policy
- Run `wayexpand certify --json` and see [CERTIFICATION.md](CERTIFICATION.md) for evidence requirements

### I'm contributing code
→ Start with [DEVELOPMENT.md](DEVELOPMENT.md)
- Development setup
- Testing requirements
- Code review checklist
- Architecture overview

---

## Complete Documentation Map

### Installation & Getting Started

| Document | Audience | Purpose |
|----------|----------|---------|
| [GETTING_STARTED.md](GETTING_STARTED.md) | New users | Install and create first snippet |
| [MIGRATION_FROM_ESPANSO.md](MIGRATION_FROM_ESPANSO.md) | Espanso users | Switch to WayExpand |
| [MIGRATION_FROM_AUTOKEY.md](MIGRATION_FROM_AUTOKEY.md) | AutoKey users | Import static phrases |
| [README.de.md](../README.de.md) | German speakers | Project overview and quick start in German |
| [UPGRADING.md](UPGRADING.md) | Existing users | Upgrade to new versions |

### Operations & Troubleshooting

| Document | Audience | Purpose |
|----------|----------|---------|
| [OPERATIONS.md](OPERATIONS.md) | All users | Daemon management, tested systemd lifecycle, logs, config reload; desktop functionality inherits backend certification |
| [TROUBLESHOOTING.md](TROUBLESHOOTING.md) | Users with issues | Fix common problems |
| [PERFORMANCE_TUNING.md](PERFORMANCE_TUNING.md) | Large-library users | Matcher limits and tuning |
| [BENCHMARKS.md](BENCHMARKS.md) | Large-library users and contributors | Measured matcher, memory, and injection latency, with reproduction commands |
| [FOR_SYSADMINS.md](FOR_SYSADMINS.md) | System admins | Deployment, monitoring, snippet examples |
| [HTTP503_WALKTHROUGH.md](HTTP503_WALKTHROUGH.md) | System admins | First-run HTTP 503 triage, target review, and command generation |
| [ACTION_BROKER_ARCHITECTURE.md](ACTION_BROKER_ARCHITECTURE.md) | SREs and security architects | Named-action policy, service lifecycle, audit sink, and same-UID trust boundary |

### Configuration & Customization

| Document | Audience | Purpose |
|----------|----------|---------|
| [CONFIGURATION_LIMITS.md](CONFIGURATION_LIMITS.md) | All users | Resource and safety boundaries |
| [COMPATIBILITY.md](COMPATIBILITY.md) | Advanced users | Exact CLI/JSON/config contracts |
| [PACKS.md](PACKS.md) | Advanced users | Local packs, Git catalogs, and command-safety rules |
| [PROFILES.md](PROFILES.md) | All users | Separate personal/work libraries and per-application profile assignment |
| [GUI.md](GUI.md) | GUI users | Interface, themes, languages, fonts, and performance |

### Enterprise & Security

| Document | Audience | Purpose |
|----------|----------|---------|
| [THREAT_MODEL.md](../THREAT_MODEL.md) | Security-conscious users | Concise protected/partial/out-of-scope threat summary |
| [SECURITY.md](../SECURITY.md) | Security-conscious users | Vulnerability reporting and detailed security model |
| [FLEET_CONFIG.md](FLEET_CONFIG.md) | Enterprise teams | Multi-layer configuration |
| [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) | Enterprise teams | Policy enforcement and compliance |
| [SECRET_MANAGEMENT.md](SECRET_MANAGEMENT.md) | Enterprise teams | Handling sensitive data |
| [SENSITIVE_DATA_LIFECYCLE.md](SENSITIVE_DATA_LIFECYCLE.md) | Security reviewers | Where sensitive text lives in memory and how long it is kept |
| [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md) | DevOps/SRE | Ansible playbooks |
| [SNIPPET_REPOSITORIES.md](SNIPPET_REPOSITORIES.md) | DevOps/SRE | Checking snippet repositories in CI and pre-commit |
| [PUPPET_INTEGRATION.md](PUPPET_INTEGRATION.md) | DevOps/SRE | Puppet modules |

### Backends & Compatibility

| Document | Audience | Purpose |
|----------|----------|---------|
| [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) | All users | What's tested vs experimental |
| [GNOME_APPLICATION_COMPATIBILITY.md](GNOME_APPLICATION_COMPATIBILITY.md) | GNOME users and QA | Per-application physical-session results on GNOME |
| [BACKENDS.md](BACKENDS.md) | Advanced users | Backend architecture |
| [BACKENDS_SENSITIVE_FIELDS.md](BACKENDS_SENSITIVE_FIELDS.md) | Advanced users | Password field protection details |
| [CAPTURE_BACKEND_TRADEOFFS.md](CAPTURE_BACKEND_TRADEOFFS.md) | Administrators | Security and compatibility trade-offs by capture route |
| [IME_COMPOSITION_ROADMAP.md](IME_COMPOSITION_ROADMAP.md) | International-input users and contributors | Current committed-text boundary and external preedit roadmap |
| [EVDEV_ACCESS_DESIGN.md](EVDEV_ACCESS_DESIGN.md) | Security-conscious administrators | Raw-input permission model and tighter-access investigation |
| [IBUS_EVDEV_OWNERSHIP.md](IBUS_EVDEV_OWNERSHIP.md) | Developers/security reviewers | Draft lease protocol for IBus ↔ evdev expansion ownership (not implemented) |
| [CERTIFICATION_MATRIX.md](CERTIFICATION_MATRIX.md) | System integrators | Desktop/protocol combinations |
| [CERTIFICATION.md](CERTIFICATION.md) | QA and system integrators | Machine-readable certification and compositor test requirements |
| [certification/evidence/README.md](certification/evidence/README.md) | QA and system integrators | Raw compositor smoke-run results |
| [evidence/kwin-keysym-pacing-2026-10-27.md](evidence/kwin-keysym-pacing-2026-10-27.md) | Contributors | Exploratory libei keysym-pacing measurements (not certification) |

### Development & Contribution

| Document | Audience | Purpose |
|----------|----------|---------|
| [DEVELOPMENT.md](DEVELOPMENT.md) | Contributors | Building, testing, contributing |
| [CONTRIBUTING.md](../CONTRIBUTING.md) | Contributors | Pull request checklist and project layout |
| [SUBSYSTEM_CONTRACTS.md](SUBSYSTEM_CONTRACTS.md) | Contributors | Guarantees that backend and cross-thread changes must keep |
| [STATE_MACHINE_INVARIANTS.md](STATE_MACHINE_INVARIANTS.md) | Contributors | State-machine rules and the tests that enforce them |
| [PACKAGING.md](PACKAGING.md) | Package maintainers | Building for distros |
| [RELEASING.md](RELEASING.md) | Maintainers | Release process |
| [REPOSITORY_GOVERNANCE.md](REPOSITORY_GOVERNANCE.md) | Repository administrators | Main-branch rules and release-check enforcement |
| [INTEGRATION_TESTING.md](INTEGRATION_TESTING.md) | Contributors/QA | Testing procedures |
| [PRODUCTION_ACCEPTANCE_CHECKLIST.md](PRODUCTION_ACCEPTANCE_CHECKLIST.md) | Release/SRE teams | Evidence gates for production deployment |
| [LIBRARY_SYNC.md](LIBRARY_SYNC.md) | All users | Optional Git sync of the snippet library |
| [TEMPLATES.md](TEMPLATES.md) | All users | Template variables and their trust levels |
| [ARTIFACT_VALIDATION.md](ARTIFACT_VALIDATION.md) | Advanced users | What `wayexpand new --validate` checks before writing a file |
| [SAFE_WORKFLOWS.md](SAFE_WORKFLOWS.md) | Advanced users | Explicit insert, reviewed file generation, and broker actions |
| [TERMINAL_CONTEXT.md](TERMINAL_CONTEXT.md) | Terminal users | Opt-in shell, SSH, Git, Kubernetes, and container context |
| [FUZZING.md](FUZZING.md) | Contributors/QA | Fuzz targets for untrusted input |

### Current Technical and Release References

| Document | Audience | Purpose |
|----------|----------|---------|
| [IBUS_ENGINE.md](IBUS_ENGINE.md) | IBus users and contributors | IBus engine behavior and protocol boundary |
| [adr/0001-evdev-best-effort-semantics.md](adr/0001-evdev-best-effort-semantics.md) | Maintainers and administrators | Accepted evdev semantics decision |
| [RELEASE_PROMOTION.md](RELEASE_PROMOTION.md) | Release maintainers | Release and package promotion checks |
| [ROADMAP.md](ROADMAP.md) | Contributors and maintainers | Open work and production blockers |

### Historical Records

Superseded plans, audits, and release checklists were removed from the tree on
2026-10-30. They remain in Git history; the last snapshot is at
[`f0df8d91:docs/archive`](https://github.com/cyberducttape/wayexpand/tree/f0df8d9159837b868156542b9cba0f305d5fb9f0/docs/archive).
Release history is in [CHANGELOG.md](../CHANGELOG.md).

---

## Organization by Topic

### By User Role

#### End Users
- [GETTING_STARTED.md](GETTING_STARTED.md) — installation
- [OPERATIONS.md](OPERATIONS.md) — daemon management
- [TROUBLESHOOTING.md](TROUBLESHOOTING.md) — fixing issues
- [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — what works where
- [GUI.md](GUI.md) — interface and customization
- [COMPATIBILITY.md](COMPATIBILITY.md) — guarantees

#### System Administrators
- [FOR_SYSADMINS.md](FOR_SYSADMINS.md) — deployment, monitoring and snippet examples
- [TERMINAL_CONTEXT.md](TERMINAL_CONTEXT.md) — opt-in shell, SSH, Git, Kubernetes, and container context reporting
- [FLEET_CONFIG.md](FLEET_CONFIG.md) — multi-machine setup
- [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) — policy enforcement

#### Enterprise Teams
- [FLEET_CONFIG.md](FLEET_CONFIG.md) — configuration layers
- [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) — policy and compliance
- [SECRET_MANAGEMENT.md](SECRET_MANAGEMENT.md) — secure data handling
- [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md) or [PUPPET_INTEGRATION.md](PUPPET_INTEGRATION.md) — deployment

#### Contributors
- [DEVELOPMENT.md](DEVELOPMENT.md) — setup and testing
- [BACKENDS.md](BACKENDS.md) — backend architecture and protocol overview
- [PACKAGING.md](PACKAGING.md) — distro packaging
- [INTEGRATION_TESTING.md](INTEGRATION_TESTING.md) — test procedures

### By Feature

#### Installation
- [GETTING_STARTED.md](GETTING_STARTED.md)
- [UPGRADING.md](UPGRADING.md)
- [PACKAGING.md](PACKAGING.md) — distro and aarch64 source builds

#### Configuration
- [GETTING_STARTED.md](GETTING_STARTED.md) — basic
- [COMPATIBILITY.md](COMPATIBILITY.md) — contracts
- [CONFIGURATION_LIMITS.md](CONFIGURATION_LIMITS.md) — boundaries

#### Expansion Matching
- [GETTING_STARTED.md](GETTING_STARTED.md) — first snippet
- [PERFORMANCE_TUNING.md](PERFORMANCE_TUNING.md) — matcher limits and large libraries
- [COMPATIBILITY.md](COMPATIBILITY.md) — matching modes

#### Command Execution
- [FOR_SYSADMINS.md](FOR_SYSADMINS.md) — examples
- [DEVELOPMENT.md](DEVELOPMENT.md) — architecture

#### App Filtering
- [FOR_SYSADMINS.md](FOR_SYSADMINS.md) — examples
- [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — support status
- [BACKENDS.md](BACKENDS.md) — technical details

#### Policy Enforcement
- [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) — complete reference
- [FLEET_CONFIG.md](FLEET_CONFIG.md) — deployment

#### Backend Selection
- [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — what's available
- [TROUBLESHOOTING.md](TROUBLESHOOTING.md) — if issues
- [BACKENDS.md](BACKENDS.md) — technical details

#### Sensitive Data
- [THREAT_MODEL.md](../THREAT_MODEL.md) — concise security boundary
- [SECRET_MANAGEMENT.md](SECRET_MANAGEMENT.md) — best practices
- [SECURITY.md](../SECURITY.md) — security model

---

## Common Workflows

### "How do I set up WayExpand?"
1. [GETTING_STARTED.md](GETTING_STARTED.md) — install for your desktop
2. [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — verify support
3. [OPERATIONS.md](OPERATIONS.md) — manage daemon

### "How do I create effective snippets?"
1. [GETTING_STARTED.md](GETTING_STARTED.md) — basic format
2. [FOR_SYSADMINS.md](FOR_SYSADMINS.md) — adaptable examples
3. [COMPATIBILITY.md](COMPATIBILITY.md) — available features

### "How do I deploy to my team?"
1. [FLEET_CONFIG.md](FLEET_CONFIG.md) — understand layers
2. [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md) — set policy
3. [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md) — automate
4. [FOR_SYSADMINS.md](FOR_SYSADMINS.md) — monitor and support

### "Something broke, how do I fix it?"
1. [TROUBLESHOOTING.md](TROUBLESHOOTING.md) — find your issue
2. [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — check if supported
3. [OPERATIONS.md](OPERATIONS.md) — check logs

### "I'm switching from Espanso"
1. [MIGRATION_FROM_ESPANSO.md](MIGRATION_FROM_ESPANSO.md) — overview
2. `wayexpand import espanso ~/.config/espanso` — import the match tree
3. [TROUBLESHOOTING.md](TROUBLESHOOTING.md) — if issues

### "I'm switching from AutoKey"
1. [MIGRATION_FROM_AUTOKEY.md](MIGRATION_FROM_AUTOKEY.md) — supported phrase pairs
2. `wayexpand import autokey ~/.config/autokey/data` — import static phrases
3. [TROUBLESHOOTING.md](TROUBLESHOOTING.md) — if issues

### "I want to contribute code"
1. [DEVELOPMENT.md](DEVELOPMENT.md) — setup
2. [DEVELOPMENT.md](DEVELOPMENT.md#code-review-checklist) — standards
3. [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md) — understand status
4. [INTEGRATION_TESTING.md](INTEGRATION_TESTING.md) — test procedures

---

## Finding Answers

### By Problem

**Can't install**
→ [GETTING_STARTED.md](GETTING_STARTED.md)

**Snippets not expanding**
→ [TROUBLESHOOTING.md](TROUBLESHOOTING.md), [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md)

**Daemon not running**
→ [OPERATIONS.md](OPERATIONS.md), [TROUBLESHOOTING.md](TROUBLESHOOTING.md)

**Want to know what's supported**
→ [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md), [BACKENDS.md](BACKENDS.md)

**Password fields not protected**
→ [SUPPORT_MATRIX.md](SUPPORT_MATRIX.md), [BACKENDS_SENSITIVE_FIELDS.md](BACKENDS_SENSITIVE_FIELDS.md)

**Need to handle secrets safely**
→ [THREAT_MODEL.md](../THREAT_MODEL.md), [SECRET_MANAGEMENT.md](SECRET_MANAGEMENT.md)

**Want to deploy to team**
→ [FLEET_CONFIG.md](FLEET_CONFIG.md), [ORGANIZATION_POLICY.md](ORGANIZATION_POLICY.md), [ANSIBLE_INTEGRATION.md](ANSIBLE_INTEGRATION.md)

**Want to contribute**
→ [DEVELOPMENT.md](DEVELOPMENT.md)

---

## External Resources

- **GitHub Issues:** https://github.com/cyberducttape/wayexpand/issues
- **Questions and bug reports:** https://github.com/cyberducttape/wayexpand/issues
- **Security:** See [THREAT_MODEL.md](../THREAT_MODEL.md) for the concise
  security boundary and [SECURITY.md](../SECURITY.md) for vulnerability reporting
- **Changelog:** [CHANGELOG.md](../CHANGELOG.md)

---

## Navigation Tips

- **Breadcrumbs:** Each major document shows its place in the hierarchy
- **Cross-references:** Documents link to related topics
- **Workflow guides:** See "Common Workflows" section above for guided paths
- **Search:** Use your browser's search (Ctrl+F) to find topics

Welcome! Start with the workflow that matches your needs above. 🎉
