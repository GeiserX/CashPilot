# Update the Unraid listing

After the CashPilotClub release is public, the release workflow updates all three
templates in this folder. The dashboard, worker and socket proxy use the same
exact CashPilotClub version. The proxy image includes its policy.

Community Applications reads the copy in
[GeiserX/docker-templates](https://github.com/GeiserX/docker-templates/tree/main/drumsergio).
For each release, copy the three templates from CashPilotClub `main` into that
repository's `drumsergio/` folder. Check that the tags match the published
release, then open one pull request in `docker-templates` with the three files.
Publish them together so the worker and proxy always agree.
The **Unraid template mirror** workflow checks the live copy daily.

Installed containers keep the repository values saved in Unraid. See
[App stores](../docs/app-stores.md#unraid-community-applications) for updating
the installed containers and their policy.
