# Governance

This file says who runs CashPilotClub, how decisions are made, how security reports are handled, and what happens if the maintainer stops. CashPilot is now CashPilotClub; the repository, the Docker images and the code keep the old `cashpilot` names.

## Maintainer

CashPilotClub has one maintainer today: Sergio Fernández ([@GeiserX](https://github.com/GeiserX)). The maintainer owns this repository, the companion repositories (CashPilot-Desktop, CashPilot-android, CashPilot-web, cashpilot-mcp, cashpilot-ha), the `drumsergio/cashpilot*` images on Docker Hub and the cashpilot.club domain.

There are no other maintainers with merge rights yet. We will add one when a regular contributor wants the role and has a track record of reviewed changes here.

## How decisions are made

- **Ideas and questions** go to [GitHub Discussions](https://github.com/GeiserX/CashPilot/discussions) or the [Discord server](https://discord.gg/UzsZYAh2yk). Bugs and concrete feature requests go to [issues](https://github.com/GeiserX/CashPilot/issues).
- **Changes** come as pull requests. A pull request lands when CI is green, the automated review has run on its final code, every review finding is fixed or answered, and the maintainer merges it. See [CONTRIBUTING.md](.github/CONTRIBUTING.md).
- **The maintainer decides** what lands and what the roadmap is ([ROADMAP.md](ROADMAP.md)). When a decision goes against a proposal, the reason goes in the issue or pull request.
- **Releases** are cut by the maintainer. Every release has a changelog entry, signed images and provenance attestations.
- **Catalogue entries** follow the rules in the catalogue schema and its tests. Referral links are disclosed where a provider's terms require it.

## Security response

Report vulnerabilities privately, as [SECURITY.md](SECURITY.md) explains: a GitHub security advisory (preferred) or email to info@cashpilot.club. The maintainer acknowledges a report within 72 hours and triages it within a week. A fix ships in a patched release, and the advisory is published after the fix, with credit to the reporter if they want it.

## Succession

CashPilotClub is licensed under GPL-3.0, so anyone may fork it and keep it going.

If the maintainer can no longer maintain the project, the maintainer will hand the repositories, the Docker Hub images and the domain to a contributor who has a track record here and wants the role. If nobody does, the repositories will be archived with a note in the README that says so, so that users are not left running an unmaintained stack without knowing it.

This plan depends on the maintainer being able to act. Today nobody else holds admin access to the repositories, the Docker Hub images or the domain. If the maintainer cannot act at all, nobody can transfer or archive them, and the project continues only through forks. When a second maintainer joins (see Maintainer above), they will also get the access needed to transfer or archive the project.

## Changes to this file

Changes to this file go through a pull request like any other change.
