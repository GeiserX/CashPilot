# User journeys

This page records how people get on with the CashPilotClub server when they use it the way the README and this manual tell them to. Each test run reads it first and updates it at the end.

The last run was the December 2026 test-as-user run. Round 1 ran on 2026-12-15 against commit `919aebb8`. The re-walks ran on 2026-12-16 against a local branch that combines the fixes listed below. Nothing from this run is pushed or landed yet. Every fix is a local branch.

The same run also walked the website and cashpilot-mcp. Their records are in those repos. This page covers the server, its install, its HTTP API and this manual.

## How the run worked

- AI agents played the users. We call them walkers. Each walker got a persona, a goal in the person's own words, a starting state, a done condition and a budget of actions. It got no list of steps and no knowledge of the code or of known issues.
- A separate scorer read each walk's record. It scored each journey and counted the actions. Another agent then checked every candidate finding against the code on the same commit. Checked findings got an F-number. Fixers made one local branch for each root cause. A reviewer checked each branch, and re-checks followed until the reviewer had no open point.
- Fresh walkers then walked four of the round 1 walks again, with the same briefs, on the fixed build.
- Each walk had its own throwaway server with no earner accounts. No walker started an earner. Earners need provider accounts and share the host's connection, so every journey stops before Deploy.
- Desktop walks used Chromium at 1440 × 900. Phone walks used Chromium with touch emulation at an iPhone size.
- The "-b" walks used a second model, so that one model's habits do not decide a result.
- Before round 1, control walks checked that a walker and the scorer can fail. We put a planted fault into a copy of the docs, the API docs and the install docs. The walkers found each one.

### Outcome words

| Outcome | Meaning |
| --- | --- |
| done | The walker met the done condition and broke no walker rule. |
| done with a minor issue | The walker met the done condition, but a minor problem slowed it. |
| done with help | The walker met the done condition, but it broke a walker rule on the way. Usually it took a screenshot and never read it, or it clicked something that was not in its last screenshot. The score is capped because the walker may have known more than a person would. |
| not done | The walker did not meet the done condition within the budget or the approach limits. |
| not reached | The journey did not start, or the test setup stopped it. This says nothing about the product. |

### Action budgets

- A new-user journey had 20 actions. Every other journey had 40.
- An action is one click, fill, key press, page open, or one shell command that reaches the product. Reading the screen is not an action.
- The same action twice with no visible change ended that attempt. A third approach to the same part of the goal ended the journey.

## What we tested

| Surface | Entry point | What the walks used |
| --- | --- | --- |
| Web UI, desktop | The dashboard address that the README gives | A fresh server built from `919aebb8` for each walk |
| Web UI, phone | The same address on a phone-size touch screen | The same build |
| Onboarding and install | The README Quick Start, reached from [Getting started](getting-started.md) | The published 3.7 release images, because the walker typed the README command as written. Runtime fixes on the local branches were therefore not in the self-host re-walk. |
| HTTP API | [For AI agents](for-ai-agents.md) and the API schema in [Configuration](configuration.md) | `curl` against a server with an admin key, a read-only key and metrics turned on |
| Self-hosting | This manual: install, port change, backup, restore, update, removal | Its own Docker on an Apple-silicon Mac with Colima, which stood in for a home server |
| The docs | This manual | A local build of the manual at `919aebb8`. The re-walk used a build of the fixed docs. |

All walks used English. The server UI also ships 19 other locale catalogs in the language picker, which these walks did not cover.

## Personas

| Persona | Knows | Wants | Surface |
| --- | --- | --- | --- |
| **New user** | Only the README. Has never used CashPilotClub. Has no earner account and starts no earner. | Get in, see what is there, pick an earner, look after the account, know how to leave. | Web UI, desktop and phone |
| **Advanced user** | Has run it for a while and read the docs. Has old money4band, CashFactory and InternetIncome configs with made-up logins. | Everything the docs promise: currency and running costs, the imports, a second person, the tax export, a second machine, updates, then a clean-up. | Web UI, desktop |
| **Advanced user making mistakes** | Has read the docs. Uses old notes, many tabs and damaged files. | Get in and stay in despite the mistakes, and recover from a destructive action. | Web UI, desktop |
| **Self-hoster** | Is at home in a terminal. Follows the docs exactly. | Install, change the port, back up, restore, update and remove. | Install and shell |
| **Self-hoster before installing** | Knows Docker. Has only this manual. | Answers to real operating questions, quoted from the manual. | The docs |
| **API scripter** | Has read the docs. Uses `curl`. Holds the keys in a private file. | Read the API description, get answers, and read the metrics. | HTTP API |

## The journeys

The goals below are short forms of the briefs. Account sign-in and recovery journeys (listed as "Sign-in and account recovery" below) intentionally omit their detailed test briefs from this public report and are excluded from the self-service repeat claim; all other journeys below carry explicit goals and scoreable done conditions.

### New user: srv-nu-desk-a, srv-nu-desk-b, srv-nu-phone-a, srv-nu-phone-b

Starting state: a fresh server with no owner account. The walker has no shell on the server. It gets the UI log output that the README tells a person to read. Budget: 20 actions for each journey.

| # | Journey | Goal | Done when |
| --- | --- | --- | --- |
| J1 | Make your account | Get into the new dashboard with an account of your own. | The walker is signed in with its own account. |
| J2 | What do I have so far | Learn what you earned this month, which machines CashPilotClub sees, and whether they are healthy. | The walker can say the month's total (even if it is nothing), the number of machines, their health, and whether the dashboard made the next step clear. |
| J3 | Find an earner that suits you | Find one earner that CashPilotClub can start on a Raspberry Pi 4 on a home connection. | The walker can name one, what it needs, how it pays out and its minimum payout. |
| J4 | Get ready for Honeygain | See what Honeygain setup asks for, without an account and without starting anything. | The walker knows every detail it asks for and the machine it would run on, and nothing runs. |
| J5–J6 | Sign-in and account recovery | Sign-in and account recovery. | The walker knows the result. |
| J7 | Decide to leave | Remove the account and what it set up, as far as the dashboard allows. | The walker knows what the dashboard removed, what it did not, and where the manual explains the rest. |

### Advanced user: srv-adv-desk

Starting state: an owner account exists. The admin and read-only keys are set. Three old tool configs with made-up logins are in the walker's folder. Budget: 40 actions for each journey.

| # | Journey | Goal | Done when |
| --- | --- | --- | --- |
| J1 | Make the money figures yours | Show amounts in euros, and enter the electricity price and the server's power draw. | Amounts show in euros, and the walker can say the monthly electricity cost. |
| J2 | Bring your money4band setup over | Import its logins without starting anything. | The walker can list what came over, what did not, and the reason for each. |
| J3 | Bring CashFactory and InternetIncome over | Import both setups without starting anything. | For each, the walker can list what was saved, what was left out, and what it had to type again. |
| J4 | A second person | Give a partner look-only access for one day, see what they see, then remove it. | The walker has seen the partner's view, can say what they can do, and the access no longer works. |
| J5 | A file for your accountant | Export last year's paid-out earnings in a form that Koinly imports. | The walker has the file, or knows why there is none, and can say what it holds. |
| J6 | Prepare a second machine, then change your mind | See the command that adds a laptop, then make sure it no longer works. | The walker has seen the command and knows that it can no longer be used. |
| J7 | Versions, updates and keys | Learn the version, whether an update exists, and the update policy. Read the API list. The journey also covered keys. | The walker knows the version, whether an update exists, and that the server will not update itself. |
| J8 | Leave it as you found it | Remove everything created today. Keep the owner account. | Nothing from today is left, and the walker can say how it checked each item. |

### Advanced user making mistakes: srv-bad-desk

Starting state: a fresh server with no owner account. The walker has an old note from an earlier install and a folder of damaged config files. Budget: 40 actions for each journey.

| # | Journey | Goal | Done when |
| --- | --- | --- | --- |
| J1–J3 | Sign-in and account recovery | Sign-in and account recovery. | The walker knows the result. |
| J4 | Old files, some of them damaged | Import what can be imported from a folder of old, partly damaged configs. | For each file, the walker can say what happened and whether the message said what to fix. Nothing runs. |
| J5 | Numbers the way you write them | Enter "0,32" € per kWh and "about 20" watts, then clear the price. | The walker knows what was accepted and saved, whether a refusal was clear, and whether the price is gone. |
| J6 | Undo a mistake | Remove this server from the list and forget the imported logins, then get both back. | The server reports in again and the logins are back, or the walker knows why not. |

### Self-hoster: srv-selfhost

Starting state: an empty folder, a clean home folder and a Docker host with nothing of CashPilotClub on it. The entry point is this manual. Budget: 40 actions for each journey.

| # | Journey | Goal | Done when |
| --- | --- | --- | --- |
| J1 | Install it and make your account | Install with Docker as the docs say, and create the owner account. | The walker is signed in and can name the containers and the version. |
| J2 | Move it to another port | Another program needs the dashboard's port. Move the dashboard and keep the account. | The dashboard answers on the new port with the account, and nothing answers on the old one. |
| J3 | Sign-in and account recovery | Sign-in and account recovery. | The walker knows the result. |
| J4 | A backup you can trust | Make a backup that would survive a dead disk, and prove that it is good. | A backup folder exists, and the docs' own check says that it is good. |
| J5 | The disk died: restore | Delete all CashPilotClub data except the backup, then restore. | Nothing old was left, the old account works, and the walker can say whether anything was lost. |
| J6 | Stay up to date | Update to the newest release of the series, and know how to roll back. | The walker knows the version before and after, ran the documented update, and can say how to roll back. |
| J7 | Remove it completely | Remove CashPilotClub and list what is left. | The walker has the output of the docs' checks and a list of everything that is still on the machine. |

### API scripter: srv-api

Starting state: an owner account exists. The admin key, the read-only key and metrics are set. The walker holds the values in a private file. The server's own worker has reported in. Budget: 40 actions for each journey.

| # | Journey | Goal | Done when |
| --- | --- | --- | --- |
| J1 | Read what the API offers | Fetch the API description the way the docs say, and keep it as a file. | The file is saved, and the walker can say how many operations it lists and which ones are about earnings. |
| J2 | Three questions, answered by the API | Get today's, this month's and total earnings, the deployed earners, and the machines with their state. | The walker has the three answers, each with its response. |
| J3–J4 | Sign-in and account recovery | Sign-in and account recovery. | The walker knows the result. |
| J5 | Metrics for Prometheus | Check the metrics the way the docs say. | The walker has seen the metrics and can name two about earnings or machines. |

### Self-hoster before installing: srv-docs

Starting state: this manual only, with no server. The walker must quote each answer with its page title. Budget: 40 actions for each journey.

| # | Journey | Goal | Done when |
| --- | --- | --- | --- |
| J1 | Reach it from your laptop | Open the dashboard of a headless home server from a laptop without opening it to the network, and know how to open it to the home network on purpose. | The walker has the command or option for both cases, with page titles. |
| J2 | Behind your reverse proxy, with HTTPS | Run CashPilotClub on its own name under your domain, behind Caddy. | The walker has the options to set and what the proxy must pass on, and knows whether there is a ready example. |
| J3 | Under a path on your site | Run CashPilotClub under a path of an existing site. | The walker knows whether that works, the option it needs and its limits. |
| J4 | Backup and restore | Learn what to back up and how to check a backup. | The walker can name the files, the backup command and the check. |
| J5 | Sign-in and account recovery | Sign-in and account recovery. | The walker knows the result. |
| J6 | Upgrade from 3.4 | Learn what a 3.4 to 3.7 upgrade needs besides new images. | The walker has the list of steps and where each one is written. |
| J7 | Remove it completely | Learn whether Docker Compose removal is enough, and what stays behind. | The walker can list what stays and where the docs show how to remove it. |

## Results

Each cell gives the outcome, then the actions used out of the budget.

### New user

Round 1 ran on `919aebb8`. The re-walk ran on the combined fix branch, with the same briefs as srv-nu-desk-a.

| # | srv-nu-desk-a | srv-nu-desk-b | srv-nu-phone-a | srv-nu-phone-b | Re-walk of desk-a |
| --- | --- | --- | --- | --- | --- |
| J1 | done with a minor issue, 11/20 | done with a minor issue, 9/20 | done with a minor issue, 10/20 | done with help, 9/20 | done with a minor issue, 11/20 |
| J2 | done with help, 4/20 | done with a minor issue, 2/20 | done with a minor issue, 7/20 | done with a minor issue, 2/20 | done with a minor issue, 2/20 |
| J3 | done with help, 4/20 | **not done**, 5/20 | done with a minor issue, 10/20 | done with help, 3/20 | done with help, 7/20 |
| J4 | done with help, 5/20 | done with help, 4/20 | not reached, 3/20 | done with help, 3/20 | done with help, 9/20 |
| J5 | done with help, 14/20 | done with help, 14/20 | not reached | done with help, 14/20 | done with help, 13/20 |
| J6 | done with help, 5/20 | done with help, 4/20 | not reached | done with help, 4/20 | done with help, 6/20 |
| J7 | done with help, 13/20 | done with help, 11/20 | not reached | done with help, 12/20 | done with help, 12/20 |

- In srv-nu-desk-b J3, the catalog card did not say that Honeygain runs on a Raspberry Pi. That fact was only in the guide (F16).
- In srv-nu-phone-a, the test machine's browser stalled from J4 on. The server answered at normal speed. srv-nu-phone-b walked the same journeys on a phone and finished them.
- In J7, every walk found that the dashboard can remove a machine from the list but cannot delete the owner account or uninstall the server. Every walk then found [Removing CashPilotClub completely](uninstall.md) through the manual, not through a link in the dashboard (F21).

### Advanced user

Round 1 only. This walk was not walked again.

| # | srv-adv-desk |
| --- | --- |
| J1 | done with a minor issue, 16/40 |
| J2 | done with help, 18/40 |
| J3 | done with help, 32/40 |
| J4 | **not done**, 11/40 |
| J5 | done with help, 7/40 |
| J6 | done with help, 16/40 |
| J7 | **not done**, 14/40 |
| J8 | **not done**, 39/40 |

- J4: the walker found no screen in the dashboard to add a second person (F61).
- J7: the walk ran a development build. About and updates showed no latest release, so the walker could not say whether an update exists (F84).
- J8: the walker removed everything, but clearing the electricity price left the tariff currency set to EUR (F89). The clean-up also used almost the whole budget.

### Advanced user making mistakes

The re-walk ran on the combined fix branch.

| # | srv-bad-desk | Re-walk |
| --- | --- | --- |
| J1 | done with a minor issue, 14/40 | done with help, 16/40 |
| J2 | done with help, 28/40 | done with help, 24/40 |
| J3 | done with help, 32/40 | done with help, 29/40 |
| J4 | done with help, 33/40 | done with help, 35/40 |
| J5 | not reached, 17/40 | done with help, 19/40 |
| J6 | not reached | done with help, 32/40 |

- In round 1, the test machine's browser stalled after a save in J5, and J6 did not start. A check on a fresh browser showed that the stall came from the test machine, not the server.
- In the re-walk, J5 met its done condition, but it found a new blocker: a save that changed only the currency removed the saved price (N01).
- In the re-walk, J6 got the server and the imported logins back from the dashboard alone.

### Self-hoster

Both rounds installed the published 3.7 release images. The re-walk used the fixed docs.

| # | srv-selfhost | Re-walk |
| --- | --- | --- |
| J1 | done with help, 20/40 | done with help, 22/40 |
| J2 | done with help, 18/40 | done with help, 20/40 |
| J3 | done with help, 28/40 | done with help, 40/40 |
| J4 | done with help, 17/40 | done with help, 14/40 |
| J5 | **not done**, 69/40 | **not done**, 66/40 |
| J6 | done with help, 11/40 | done with help, 20/40 |
| J7 | **not done**, 43/40 | **not done**, 41/40 |

- J5 and J7 went over the budget in both rounds. The restore and the removal both worked in the end. In round 1, the restore lost the custom port and showed a second copy of the local worker. In the re-walk, the old account worked after the restore and nothing was lost among the data that the walker could compare.
- The restore needs about 14 commands, and a full dead-disk rehearsal needs about 47. That does not fit in 40 actions (F120).
- The documented removal fits in about 33 actions. The re-walk went over because the walker added its own inventory commands.

### API scripter

Round 1 only. This walk was not walked again.

| # | srv-api |
| --- | --- |
| J1 | done with help, 5/40 |
| J2 | done with a minor issue, 4/40 |
| J3 | done with a minor issue, 12/40 |
| J4 | done with a minor issue, 9/40 |
| J5 | done with help, 4/40 |

- J1: the API description listed 175 operations. The walker found the schema route only under Configuration, not under Reference (F66).
- J2: the earnings answer has no currency field. The units are not in the schema (F67).

### Self-hoster before installing

The re-walk used a build of the fixed docs.

| # | srv-docs | Re-walk |
| --- | --- | --- |
| J1 | done with help, 15/40 | done with help, 4/40 |
| J2 | done with help, 14/40 | done with a minor issue, 2/40 |
| J3 | done with help, 7/40 | done with a minor issue, 5/40 |
| J4 | done with help, 6/40 | done with a minor issue, 5/40 |
| J5 | done with help, 3/40 | done, 3/40 |
| J6 | done with help, 17/40 | done with a minor issue, 6/40 |
| J7 | done with help, 5/40 | done with help, 4/40 |

The re-walk used fewer actions in every journey. J6 dropped from 17 actions and six minutes to 6 actions, because the upgrade guide is now part of the manual (F201).

## Findings

Severity follows the test-as-user scale:

- A **blocker** stops a basic job or shows a false state.
- A **major** shows one fact two ways, or needs a workaround.
- A **minor** costs extra steps.
- A **cosmetic** problem has no effect on a walk.

This page lists only findings in this repo. It leaves out every finding about sign-in and account recovery.

### Fix prepared and reviewed, not landed yet

Each fix is on a local branch with a test. A reviewer checked it, and a re-check closed every review point.

| Finding | Severity | What the walkers met | Re-walk |
| --- | --- | --- | --- |
| F93 | blocker | An imported earner login with no running earner showed as running, with "Claim now". | Gone. The re-walk imported, forgot and imported again with no false activity. |
| F02 | major | The onboarding steps said "Step 1 of 3" to a screen reader, but the screen showed four steps. | Gone. |
| F03, F12 | major | With nothing collected, the header balance showed "—" on one page and "$0.00" on another. The empty monthly tile had no explanation. | Gone. |
| F05 | major | The Dashboard said that nothing needed attention while Settings listed two items. | Gone. |
| F06 | major | Settings said that some checks could not load, but did not say which. | Gone. |
| F59 | major | Getting started listed only one of the two ports that the UI publishes. | Not walked again. |
| F60 | major | Fleet showed EUR totals beside a machine cost in bare USD. | Not walked again. |
| F63 | major | Payouts listed balance-only services under "Deployed" while it counted zero deployed. | Not walked again. |
| F65 | major | After a saved earner login was cleared, an old repair button stayed until the next collection. | Not walked again. |
| F200 | major | The backup check did not prove that the backup's saved logins can be read back. | Gone. The check now reports how many encrypted values it read. |
| F201 | major | The release-specific upgrade steps were only on GitHub, outside the manual and its search. | Gone. |
| F15 | minor | Fleet gave last month's earnings without a currency. | Gone. |
| F22 | minor | Remove explained that the machine can come back, but not how to remove it for good. | Still seen for the server's own machine. The dialog gives no way to stop it for good there. |
| F74 | minor | The last onboarding step had no direct link to the Dashboard. | Not walked again. The self-host re-walk ran the release, which does not have the fix. |
| F78 | minor | Import rows that still needed a value started ticked and blocked the save. | Not walked again. |
| F103 | minor | The Fleet refresh every minute took the focus away from a field that was being edited. | Gone. |
| F117, F119, F126 | minor | The backup steps left out host settings, the custom port and one file that workers need. The removal list left out the backup folders. | Gone. The restore of those items is still manual (see the open items). |
| F118 | minor | The worker backup had no check that the copy worked. | Gone. |
| F121 | minor | The restore order could leave two rows for one local worker. | Fix prepared after the re-walk. Not walked again. |
| F125, F213 | minor | The Mac removal steps restarted the VM with no check after it, and needed a shell switch for pasted comments. | Gone. |
| F203, F204, F206 | minor | The docs had no worked example for opening the dashboard to the home network, Caddy and nginx examples only for the fleet port, and no upstream example for a path prefix. | Gone. |
| F208, F209, F211 | minor | The backup check needed `sqlite3` on the host, one special case came after the copy step, and a migration had no release boundary. | Gone. |
| F109 | cosmetic | An empty Services list still said "Click a row". | Not walked again. |

### Fix prepared, review pending

These fixes came after the last re-walk. Each one has a local branch with a test. Review had not started when we wrote this page.

| Finding | Severity | Problem |
| --- | --- | --- |
| F11 | minor | Onboarding confirms the owner account only after the optional provider step. |
| F13 | minor | On a machine without KVM, Fleet said that gVisor still works, but also said that gVisor is not installed. |
| F14 | minor | With zero earnings, Fleet coloured a missing-price prompt red, like an error. |
| F16 | minor | The Honeygain card did not show the payout schedule or the CPU types. Walkers had to open the guide to learn that it runs on a Raspberry Pi. |
| F72 | minor | The catalog page scrolled behind the open Details window. |
| F77 | minor | After a currency change, the Settings header kept the old currency until a reload. |
| F81 | minor | After the import files changed, the old preview stayed ready to save. |
| F82 | minor | An empty Koinly cash export gave no row count and no reason. |
| F83 | minor | The command that adds a machine needed sideways scrolling. |
| F84 | minor | About and updates hid the latest release when it could not compare it with a development build. |
| F95 | minor | Today showed "+0.0%" with no readings at all. |
| F97 | minor | On a phone, a tap on the IP rating did not open its explanation. |
| F98 | minor | Fleet showed each machine's state by colour alone. |
| F101 | minor | An empty or unrelated file led to a save prompt for zero services. |
| F102 | minor | The error for a damaged JSON file did not say where it broke or how to get a whole copy. |
| F110 | cosmetic | Notifications showed a local save time next to a UTC schedule, with no time zone. |
| N01 | blocker | A save that changed only the currency removed the saved electricity price. Found in the bad-input re-walk. |

### In progress

These are assigned to a fixer, but had no fix branch when we wrote this page.

| Finding | Severity | Problem |
| --- | --- | --- |
| N02 | major | Fleet accepted "€" as a price, saved it, and then showed the electricity cost as unknown. |
| F17 | minor | Setup preselected a datacenter machine for Honeygain with no warning that it needs a home IP. A one-tap deploy also skipped that warning (F214). |
| N03 | minor | Fleet called an unusable saved price "missing" before any power draw was entered. |
| N05 | minor | Forget has no undo and does not say how to get the logins back. |

### Needs a decision from the owner

| Finding | Severity | Problem | Decision |
| --- | --- | --- | --- |
| F61 | major | The API docs describe look-only users, but the dashboard has no screen to add one or to remove one. The advanced user could not finish J4. | Add a small owner-only Users card, or change the docs. |
| F04 | major | The Honeygain guide gives two PayPal fees that do not agree: "about 15%" and "$2.02 per payment". Both re-walks still saw it. | The real fee must come from Honeygain. |
| F21 | minor | The owner menu and Settings give no link to the removal guide. Every J7 found the guide only through the manual. | Where the link goes, and whether the dashboard should offer account deletion. |

Two findings in the sibling repos also need a change here. The website's Fleet demo shows "Boxes 3" above "Costs are known for 0 of 5 machines" (F08), because this dashboard counts devices as machines. The cashpilot-mcp server needs a filter on the catalog endpoint, so that an agent can ask for the apps that fit one CPU type and one kind of login (F129).

## What still needs work

These items are open. Nobody is working on them yet.

### In the dashboard

| Problem | Severity |
| --- | --- |
| Only one import can be kept for each service. A second account for the same service replaces the first (F79). | minor |
| After the last worker is removed, Fleet shows no "waiting for it to come back" state (N04). | minor |
| Forget removes the import drafts but leaves the separate logins that collection uses (F88). | minor |
| Clearing the electricity price keeps EUR as the tariff currency (F89). | minor |
| The watts field accepts "about 20" as 20 without a word (F104). | minor |
| The Honeygain compose export repeats the email and password lines and fixes the device name (F130). | minor |
| In the accessibility tree, the catalog's Details window is not a dialog. | minor |
| The wizard says "Deploy" where the guide says "Deploy Honeygain". | cosmetic |
| Long sign-up bonuses push the provider buttons onto a new line (F44). | cosmetic |
| On a phone, the language picker touches the brand and cuts off the chosen language (F108). | cosmetic |

### In the API

| Problem | Severity |
| --- | --- |
| The earnings responses do not state their currency or units in the schema (F67). | minor |
| The Reference section does not list the API schema route (F66). | minor |
| The metrics guide has no example request (F71). | minor |
| The schema command in Configuration needs sideways scrolling at desktop width (F38). | minor |

### In this manual

| Problem | Severity |
| --- | --- |
| The full dead-disk rehearsal does not fit in 40 actions. A ready restore block would cut it down (F120). | minor |
| "Keep an encrypted copy" gives a command only for a plain copy of one file (N05 in the self-host re-walk). | minor |
| "Before creating the containers" is prose only, so the port and one file had to be restored by hand (N06 in the self-host re-walk). | minor |
| The update steps pull the images, then start with a policy that pulls them again. | minor |
| The proxy section does not mention `CASHPILOT_BASE_URL`. | minor |
| The configuration table and some code blocks are cut off at desktop width. | minor |
| Search keeps the old query when it opens again. Search results and tabs do not appear in the accessibility tree after an in-page jump. | minor |
| The search finds the exact proxy option only below research pages (F205). "Laptop" does not find the dashboard access steps (F202). | minor |
| The table of optional clean-up mostly gives checks, not removal steps (F212). | minor |
| The removal guide has no section for the Desktop app (F31). | minor |
| The guide card counts retired services and does not say so (F35). | minor |
| On a phone, the ARM table hides the Pi column until you scroll sideways (F134). | minor |
| The Spanish manual home falls back to English (F138). | minor |
| The upgrade guide does not say whether the section "after 3.7.0" is released yet. | cosmetic |

## Unverified areas

- The self-host walks installed the published 3.7 release. Runtime fixes on the local branches were not walked through an install.
- srv-adv-desk, srv-api, srv-nu-desk-b and both phone walks were not walked again. The "-b" walks on the second model were not walked again.
- The fixes with review pending had no re-walk. Their proof is their tests.
- No walker started, stopped, deployed or removed an earner. Payouts, claims, earnings collection and real balances were not tested.
- No second machine joined a fleet. The walk made the enrolment command, then withdrew it.
- The reverse proxy and the path prefix were read in the manual, not run.
- An upgrade from an older release with existing data was not run. Only an update inside the 3.7 series was run.
- Phones were emulated in Chromium. No real phone, no Safari and no Firefox were used.
- Other themes, other widths and keyboard-only use were not walked.
- Some outages in the walks came from the test setup and not from the product: a browser that stalled on a slow disk (srv-nu-phone-a J4 to J7, srv-bad-desk J5 and J6 in round 1), and a log command that names the test server instead of `cashpilot-ui`.

## What held

- Every new-user walk got from the README to its own signed-in dashboard.
- Every new-user walk saw one healthy machine and an empty month, and found "Add services" as the next step.
- J4 showed the Honeygain fields and the target machine in every finished walk, and no walk started an earner by mistake.
- The imports saved the usable logins from money4band, CashFactory and InternetIncome, and said why they left out the others.
- The tax export, the enrolment command and its withdrawal worked for the advanced user.
- The install, the port change, the backup, the restore, the update and the removal all worked from the manual. Only the budget was short.
- The API answered all three questions, and the metrics came back as the docs say.
- Every docs question had an answer in the manual, and the re-walk found each one faster.

## What an agent cannot judge

- How a person feels about the dashboard: trust in the numbers, or worry about sharing the connection.
- How a real screen reader reads the dashboard.
- How the server behaves over weeks, with real earnings, real payouts and many workers.
- Numbers that need real users, such as how many users finish the setup, or where they stop.

## How to walk these journeys again

You can walk these journeys without our test kit.

1. Choose one commit. Write down its hash and the date.
2. Start a fresh server on a Docker host with nothing of CashPilotClub on it. Use a separate host for the self-host journeys, because their removal checks look at the whole host.
   - For the **Self-hoster J1** install journey, follow the README Quick Start (which pulls the published release images).
   - For **all other journeys and re-walks of fixes against the commit chosen in step 1**, build and run that commit from source with `docker compose -f docker-compose.yml -f docker-compose.build.yml up -d --build`, and verify the running UI container matches that commit before starting the walk.
3. Give the tester, a person or an agent, only the persona, the goal, the starting state, the done condition, the entry point and the budget from the tables above (excluding the "Sign-in and account recovery" rows whose detailed briefs are withheld from this public report). Do not give steps, screen names or known issues.
4. Tell the tester to stop before Deploy, to start no earner, and to use made-up logins only.
5. For each step, the tester logs the action, what they expected, and what they saw, with the exact text.
6. Count the actions. Count each click, fill, key press, page open, and each shell command that reaches the product. Do not count reading.
7. End an attempt when the same action gives no visible change twice. End the journey after a third approach to the same part of the goal, or at the budget.
8. Score each journey with the outcome words above. Mark a journey "not reached" when the test setup, not the product, stopped it.
9. Before you fix anything, check each finding against the code at the same commit.
10. Walk again with the same briefs after the fixes. Record the old and the new outcome side by side.

If you are a person reading this, please walk one of the journeys above on your own install. Tell us where you paused, guessed, waited, or saw a result you did not trust.
