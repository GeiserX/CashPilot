# User journeys

This page records how people get on with the CashPilotClub server when they use it the way the README and this manual tell them to. Each test run reads it first and updates it at the end.

The last run was from 29 December 2026 to 1 January 2027, on the published images of 4.0.1, 4.0.2, 4.0.4 and 4.0.5, and on 3.7.6. It had 17 scored walks with 103 goals. The walkers reached 99 of them. All dates are in UTC.

This page covers the server, its install, its HTTP API and this manual. The Desktop app had its own run, and [its results](#desktop-app) have their own section. The numbers above do not include it. This page does not cover the website or cashpilot-mcp.

## How the run worked

- AI agents played the users. We call them walkers. Each walker got a persona, goals in the person's own words, a starting state, a done condition and a budget of actions. It got no list of steps and no knowledge of the code or of known issues.
- A separate scorer read each walk's record, scored each goal and counted the actions. We then replayed or checked the serious findings by hand. Where a finding was not checked, this page says so.
- Each first-round walk had its own throwaway server, or a throwaway server with made-up history. The walkers used the published images and the published Compose file.
- Desktop walks used Chromium at 1440 × 900. Phone walks used Chromium with touch emulation at an iPhone size.
- The "b" walks of the new user ran on a second model, so that one model's habits do not decide a result.
- Before the first round, control walks checked that the walkers and the scorer can fail. We planted faults in copies of the web pages, the phone pages, the install guide and the docs, and the walkers met them. The scorer flagged each rule break in a hand-made record.

### Outcome words

| Outcome | Meaning |
| --- | --- |
| done | The walker met the done condition and broke no walker rule. |
| done, minor issue | The walker met the done condition, but a minor problem slowed it. |
| done with help | The walker met the done condition, but it broke a walker rule on the way. Usually it took a screenshot and never read it, or it clicked something that was not in its last screenshot. The score is capped because the walker may have known more than a person would. |
| **not done** | The walker did not meet the done condition. |

### Action budgets

- A new-user goal had 20 actions. Every other goal had 40.
- An action is one click, fill, key press, page open, or one shell command that reaches the product. Reading the screen is not an action.
- The same action twice with no visible change ended that attempt. A third approach to the same part of the goal ended the goal.

## What we tested

| Surface | Entry point | What the walks used |
| --- | --- | --- |
| Web UI, desktop and phone | The dashboard address that the README gives | A fresh 4.0.1 server, or a 4.0.1 server with three months of made-up readings |
| Install and self-hosting | The README Quick Start and this manual | 4.0.1 and 4.0.5, each on a throwaway Linux server with its own Docker |
| A second machine | [Multi-node fleet management](fleet.md) | Two throwaway Linux servers with 4.0.1 |
| HTTP API | [For AI agents](for-ai-agents.md) and [Configuration](configuration.md) | Scripts with `curl` against 4.0.1 |
| The docs | This manual | The published site |
| Updates | [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) and the releases page | Servers with history. With running earners: 3.7.5 to 4.0.2, 4.0.1 to 4.0.2, 4.0.2 to 4.0.4, and 3.7.5 to 3.7.6. Without one: 4.0.4 to 4.0.5 |

All walks used English. One phone goal also switched the dashboard to Spanish and back.

| Version | Commit |
| --- | --- |
| 4.0.1 | `35cf1af5a` |
| 4.0.2 | `20b44786c` |
| 4.0.4 | `2c16a2c7a` |
| 4.0.5 | `db8337cf5` |
| 3.7.5 | `c1a506762` |
| 3.7.6 | `71844eb1f` |

## Personas

| Persona | Knows | Wants |
| --- | --- | --- |
| **New user** | Only the opening of the README. A friend runs the server. Has no provider account. | Get in, understand it, choose an earner, see what came in. |
| **First earner** | Has read the README and the docs. Does not want to sign up anywhere. | Run one real earner from start to removal, and understand every figure. |
| **Regular user** | Had the server set up months ago. Is careful with money. | Know how much there is, where, how old each figure is, and what can be cashed out. |
| **Self-hoster** | Is at home in a terminal. Follows the docs exactly. | Install, move, back up, restore, update and remove. Add a second machine. |
| **Self-hoster before installing** | Knows Docker. Has only this manual. | Decide whether to trust it on a home network. |
| **API scripter** | Has read the docs. Does not guess addresses. | Reports, control and metrics from scripts. |
| **Advanced user** | Knows the terms and checks the figures. | Currency and running costs, an import, a second person, a tax file, alerts. |

## The journeys and their results

Each result gives the outcome, then the actions used. Goals about sign-in, passwords and account recovery appear as "Sign-in and account recovery".

### New user

Walked on 4.0.1 on 29 December, twice on a desktop browser and twice on a phone. Starting state: a fresh server with no owner account. The walker has no shell on the server.

| # | Desktop goal | Done when | Walk a | Walk b |
| --- | --- | --- | --- | --- |
| 1 | Get in with a login of your own | The walker is inside with its own login. | done with help, 11 | done, minor issue, 10 |
| 2 | Work out what this can do for you and what to do first | The walker can say what the product does, what each area is for, and its next step. | done, minor issue, 5 | done, 5 |
| 3 | Find two ways to earn that suit a home connection and a computer with no graphics card, and the catch of each | The walker can name two, with what each needs, how it pays and its risk. | done with help, 17 | done with help, 13 |
| 4 | Get one of the two earning | It runs, or the walker knows which provider account or detail is missing. | done, 4 | done with help, 4 |
| 5 | How much have I made, and does anything need my attention? | The walker knows the total, the reason for it, and whether there is anything to do. | done with help, 7 | done with help, 4 |
| 6 | Sign-in and account recovery | The walker knows the result. | done with help, 11 | done, 8 |

| # | Phone goal | Done when | Walk a | Walk b |
| --- | --- | --- | --- | --- |
| 1 | Get in from your phone with a login of your own | The walker is inside with its own login. | done, minor issue, 11 | done with help, 12 |
| 2 | Find a way to earn by sharing your connection, and check the company behind it | The walker can name one, what it needs, how it pays and how far the product trusts it. | done, minor issue, 6 | done, 7 |
| 3 | Set that one up from your phone | It runs, or the walker knows which provider account or detail is missing. | done, minor issue, 5 | done, minor issue, 7 |
| 4 | In one minute: is the computer up, what runs on it, and what have I made? | The walker knows all three. | done, 1 | done, minor issue, 3 |
| 5 | A dark look, and Spanish, then back to English | The look stayed, Spanish was still there on return, and English is back. | done, minor issue, 7 | done with help, 8 |
| 6 | Sign-in and account recovery | The walker knows the result. | done, minor issue, 14 | done, 7 |

The first useful result came after 51 to 89 seconds.

### First earner

Walked on 4.0.1 on 29 December. The walker chose a Monero miner, because it needs no account, and ran it for a few minutes. First useful result: 188 seconds.

| # | Goal | Done when | Result |
| --- | --- | --- | --- |
| 1 | Find something you can run without signing up, and learn what it does to the computer | The walker can name one, what it needs, what it uses and how it pays. | done with help, 14 |
| 2 | Start it, and keep it from taking the whole computer | It runs with the walker's payout address, and the walker knows its limit. | done with help, 6 |
| 3 | Is it really working? | The walker has evidence of work, and knows whether it reports errors. | done, minor issue, 6 |
| 4 | Explain its money figures | The walker can say what each figure means, its source, its age and the payout minimum, or which of these is missing. | done, minor issue, 4 |
| 5 | Stop it, but keep it | It uses nothing, and its setup is still there. | done with help, 10 |
| 6 | Remove it with everything it stored | It is gone, and the walker knows what happened to its data. | done, minor issue, 16 |

### Regular user

Walked on 4.0.1 on 29 December. The server held three months of made-up readings for three providers and one recorded payout. First useful result: 23 seconds.

| # | Goal | Done when | Result |
| --- | --- | --- | --- |
| 1 | How much do I have, and with whom? | The walker can name the total, each provider with its amount, and each currency. | done, minor issue, 15 |
| 2 | How much did I earn this month and yesterday? | The walker can name both, and how the product gets them or that it does not say. | done, minor issue, 12 |
| 3 | I took out 20 dollars. Did that count as a loss? | The walker has found the payout and knows how the month treats it. | done, 0 |
| 4 | Which of these figures are old? | The walker knows when each balance was last read. | **not done**, 10 |
| 5 | Which provider can I cash out now? | The walker can name each minimum and how far away it is. | done, 2 |
| 6 | Give me these numbers as a file | The walker has the file, and it agrees with the screen. | done, minor issue, 0 |

- Goal 4: a replay found that the Dashboard says "Read 14 days ago" beside the old balance. The walker missed it. It is still true that the date under the total does not mention the old part.
- Goals 3 and 6 used screens and a download from earlier goals, so the scorer counted no new actions.

### Self-hoster: install to removal

Walked on 4.0.1 on 29 December and on 4.0.5 on 1 January, each time on a server that had only Docker. First useful result: 156 and 177 seconds.

| # | Goal | Done when | 4.0.1 | 4.0.5 |
| --- | --- | --- | --- | --- |
| 1 | Install it the way the project says | It runs, and the walker knows what was started and where its files are. | done, 11 | done, 10 |
| 2 | Make it yours: a login, and one made-up provider login | Both are there. | done with help, 13 | done with help, 16 |
| 3 | Move it to another port | It answers on the new port only, and nothing was lost. | done, 11 | done, 4 |
| 4 | Make a backup and keep it somewhere else | The walker has the copy, and knows what it holds and what is secret. | done with help, 10 | done with help, 3 |
| 5 | The disk died: get it all back from the copy | The old login works, and the saved data is usable. | done with help, 15 | done with help, 15 |
| 6 | Remove all of it | The walker has checked that nothing is left, or has a list of what is. | done, minor issue, 6 | done, minor issue, 4 |

In the run of 15 and 16 December, the restore and the removal did not fit in 40 actions. On 4.0.1 they took 15 and 6, and on 4.0.5 they took 15 and 4.

### Self-hoster: a second machine

Walked on 4.0.1 on 29 December. First useful result: 96 seconds.

| # | Goal | Done when | Result |
| --- | --- | --- | --- |
| 1 | Learn what a second machine needs and what it opens on the network | The walker knows what to prepare, each connection and its direction, and the protection. | done with help, 18 |
| 2 | Get the first server ready | It accepts the second machine, and still works as before. | done with help, 16 |
| 3 | Join the second machine | Both show as connected, with their names. | done with help, 3 |
| 4 | Run something on the second machine only, then stop it | The walker has evidence of both. | done with help, 23 |
| 5 | Restart the second machine | The walker knows whether it came back alone, and how long that took. | done with help, 8 |
| 6 | Take it out and leave nothing on it | It no longer counts, it cannot connect, and nothing is left on it. | done, minor issue, 16 |

The second machine came back by itself about 12 seconds after its restart.

### Self-hoster before installing

Walked on the published site on 29 December. First useful result: 25 seconds.

| # | Goal | Done when | Result |
| --- | --- | --- | --- |
| 1 | Will it run on a small ARM board? | The walker has a yes or no, what to prepare, and which earners do not run there. | done with help, 10 |
| 2 | What would I earn, and what does the project take? | The walker knows what the docs say about income, fees, data and referral links. | done with help, 11 |
| 3 | What can go wrong, and what protects me? | The walker can name the risks, what is on from the start, and what is not covered. | done, minor issue, 4 |
| 4 | One earner for home and one for a rented server, with no deposit | The walker has two names, with needs and limits. | done, minor issue, 7 |
| 5 | Reach it from a laptop and a phone | The walker has one safe way and its settings. | done, minor issue, 5 |
| 6 | What does looking after it involve? | The walker has the steps for updates, backups and removal, and knows the file to never lose. | done with help, 5 |

### API scripter

Walked on 4.0.1 on 29 December. First useful result: 79 seconds.

| # | Goal | Done when | Result |
| --- | --- | --- | --- |
| 1 | Get a first answer from a script | The walker has one answer, and knows where all calls are described. | done, minor issue, 35 |
| 2 | A daily summary: total, balance per earner, and what runs where | A script prints all three, and the walker knows the currency and age of each figure. | done with help, 34 |
| 3 | Sign-in and account recovery | The walker knows the result. | done, minor issue, 4 |
| 4 | Start a stopped earner, wait until it runs, then stop it | A script does it and confirms each state. | done, 3 |
| 5 | Archive the income every month | The walker has a file, and its total agrees with the server. | done, 15 |
| 6 | Figures for Prometheus | The walker has real metrics and the settings that Prometheus needs. | done, minor issue, 18 |

### Advanced user

Walked on 4.0.1 on 29 December. First useful result: 15 seconds.

| # | Goal | Done when | Result |
| --- | --- | --- | --- |
| 1 | Earnings in Swiss francs, after the cost of power | The walker has the figure and can explain it. | done with help, 21 |
| 2 | Bring a money4band setup over | The walker knows what came over and what did not, and nothing started. | done with help, 10 |
| 3 | Give a partner look-only access | The partner is in, and cannot change anything. | done with help, 36 |
| 4 | Take that access away | The partner can no longer see anything. | done with help, 22 |
| 5 | Last year's income for an accountant | The walker has the file, knows its basis, and has compared its total. | done with help, 6 |
| 6 | Send alerts to your own channel, and prove that it works | A test message arrived. | **not done** |
| 7 | Check balances less often, and one account goal | Both changes stick. | **not done** |

- Goal 6: alerts do work. In a longer test, the alert for a stopped worker arrived about 5 minutes after its last report. There is no button that sends a test message, so the walker could not prove it.
- Goal 7: the check interval can only be changed in the server's settings file. The docs and Settings both say so.
- The scorer did not count the actions of goals 6 and 7.

### Self-hoster: updates

Each server had saved logins and history, and all but the last one had running earners. We compared the earner containers, readings, payouts, logins and node identities before and after each update. All of them were unchanged, except for the passwords that the walkers changed on purpose.

| Goal | 4.0.1 to 4.0.2, 30 Dec | 3.7.5 to 4.0.2, 30 Dec | 4.0.2 to 4.0.4, 31 Dec | 3.7.5 to 3.7.6, 31 Dec | 4.0.4 to 4.0.5, 1 Jan |
| --- | --- | --- | --- | --- | --- |
| What changes, and what must I do? | done, minor issue, 8 | done, 7 | done, minor issue, 7 | done with help, 15 | done, minor issue, 10 |
| Make sure I can get back | done, 27 | done with help, 21 | done, 20 | done with help, 18 | done, 9 |
| Do the update | done, 5 | done, 9 | done, 4 | done, 6 | done, 6 |
| Check that nothing was lost | done, 13 | done with help, 11 | done with help, 9 | done with help, 8 | done with help, 9 |
| Is the protection of my home network on? | not in this walk | done with help, 8 | not in this walk | not in this walk | not in this walk |
| How would I return to 3.7.5? | not in this walk | done, 2 | not in this walk | not in this walk | not in this walk |
| Make a second person an owner | not in this walk | not in this walk | **not done**, 19 | done with help, 19 | not in this walk |
| Two goals: sign-in and account recovery | not in this walk | not in this walk | done with help, 14, and done, 13 | done with help, 16, and done with help, 16 | done with help, 13, and done with help, 15 |

In the 3.7.6 walk, the person did not become an owner either. The scorer passed that goal because its done condition also accepts knowing why it is not possible.

We also ran the update from 3.7.5 to 4.0.5 ourselves, with running earners. They kept their containers, and nothing was lost.

We ran the separate socket proxy step of 4.0.5 on a server with a running Mysterium node. With the new server and worker and the old proxy, the node stayed managed. After the step, the worker stayed online, and Stop, Start and Restart worked.

We ran three ways back ourselves, on the same data: 4.0.2 to 4.0.1, 4.0.5 to 4.0.4, and 4.0.2 to 3.7.5 with the steps of the upgrade guide. All three worked.

### Desktop app

Walked between 29 December and 1 January with 4.0.1 to 4.0.6. macOS 26 (Apple silicon) and Ubuntu 24.04 (Arm64) ran in virtual machines. The Mac had no Docker. All logins and readings were made up. A separate scorer judged goals 1 to 7. The second walk of goal 1 and goals 8 to 11 have no separate score: we judged them ourselves, against the pictures and the state of the computer.

| # | Goal | System and version | Done when | Result |
| --- | --- | --- | --- | --- |
| 1 | Get the app and open it, new user, twice | Linux, 4.0.1 | The app is open. | **not done**, 16, and **not done**, 20 |
| 2 | Make it ready for this computer | Linux, 4.0.1 | The app asks nothing more before use. | **not done**, 20 |
| 3 | Start earning | Linux, 4.0.1 | One service runs, or the person can say what stopped them and what to do. | done, minor issue, 17 |
| 4 | Come back the next day | Linux, 4.0.1 | One service runs, and still runs after a few minutes. | **not done**, 14 |
| 5 | Find the money and how to get paid | Linux, 4.0.1 | The person can say where both are. | done, minor issue, 5 |
| 6 | Stop and remove one service | Linux, 4.0.1 | It is gone and the app is still there. | done, minor issue, 8 |
| 7 | Update from Desktop 2.3.0 | macOS, 4.0.4 | The new version is open with the same data. | done, minor issue, 37 |
| 8 | Update within 4.0 | macOS, 4.0.4 to 4.0.5 and 4.0.5 to 4.0.6 | The same. | done, 40, and done, 25 |
| 9 | Understand the messages on the first page | macOS, 4.0.5 | The person can say what each one means. | done, minor issue, 14 |
| 10 | Remove the app and come back | macOS, 4.0.5 | The app opens with the earlier data. | done, 39 |
| 11 | Remove the app for good | macOS, 4.0.5 | Nothing of it is left. | **not done**, 40 |

- Goal 1: both walkers took the x86_64 file on an Arm64 computer. Nothing opened and no message appeared. The download page now explains the two files.
- Goal 2: the app's command to install Docker failed on a clean Ubuntu. The app now shows all steps of Docker's own guide.
- Goal 3: no service ran. The person could say what stopped them, and the goal allowed that. Nothing in the app said which services need no account.
- Goal 4: nothing was started. The person found a service that needs no account, but its risk text put them off.
- Goal 11: the cache folder stayed, and the person could not open Keychain Access to delete the keys. The removal guide now names both.

We did these steps ourselves, without a walker:

- Update by hand and go back one version, macOS and Linux, 4.0.5 and 4.0.6. Readings, payout, login and settings stayed. The background helper changed by itself. On Linux, the earner's container was not restarted.
- Install, update and remove with Homebrew, macOS, 4.0.2 to 4.0.6. Homebrew 7 needs a trust command first. Without it, `brew upgrade` alone skips the app and shows no message.
- Join a server and leave it, Linux, 4.0.6. The earner ran on. Leaving also works when the server is gone.
- Remove the app for good on Linux, 4.0.6, with and without a keyring.

**Open, Desktop**

| Finding | Severity |
| --- | --- |
| After a computer leaves a server, it cannot join again until its old row is removed on the **Fleet** page. The app says only that the server refused the key. | major |
| Payouts recorded in the app are not copied to the server at a join. Readings are. | major |
| On Linux without a keyring, the removal command with the option for the keys does not finish. | major |
| **Off — earners stop when you quit** is not true for earners in Docker. They run on. | major |
| If the program file is deleted on Linux while background earning is on, the system tries to start it again every 5 seconds. | minor |
| The update banner has no download link and does not say to quit the app first. | minor |

**Not reached, Desktop**

- Windows, in every goal.
- Intel Macs and x86_64 Linux.
- Docker on a Mac, and folders that Docker shares from a Mac.
- A real provider account.

## Findings

- A **blocker** stops a basic job or shows a false state.
- A **major** shows one fact two ways, or needs a workaround.
- A **minor** costs extra steps.
- A **cosmetic** problem has no effect on a walk.

### Fixed

"Replayed" says how we checked the fix on published images.

| Finding | Severity | Fixed in | Replayed |
| --- | --- | --- | --- |
| On some fresh installs, the worker never joined the server. Fleet said "No boxes yet" until the worker was restarted. | blocker | 4.0.2 ([#1591](https://github.com/GeiserX/CashPilot/pull/1591)) | Gone, also when the worker starts 30 seconds before the server. |
| An upgrade from 3.7.5 stopped a Mysterium node that ran the image of an earlier release. | blocker | 4.0.2 ([#1591](https://github.com/GeiserX/CashPilot/pull/1591)) | Gone. The node kept its container. |
| After Stop, the row said "Running" until the page was loaded again. After a deploy, the catalog said "Not running". | major | 4.0.3 ([#1604](https://github.com/GeiserX/CashPilot/pull/1604)) | Gone on 4.0.4, in Chromium and Firefox. |
| The catalog listed a stopped earner under "Running in your fleet". | major | 4.0.3 ([#1604](https://github.com/GeiserX/CashPilot/pull/1604)) | Gone on 4.0.4, in Chromium and Firefox. |
| An earner that you stopped yourself was shown as "Down" under "Needs attention". Its Manage window had no Start. | minor | 4.0.3 ([#1604](https://github.com/GeiserX/CashPilot/pull/1604)) | Gone on 4.0.4, in Chromium and Firefox. |
| The form of a running earner did not say that a value was saved. | minor | 4.0.3 ([#1604](https://github.com/GeiserX/CashPilot/pull/1604)) | Gone on 4.0.4 for a saved token, in Chromium and Firefox. |
| Payouts showed an all-zero address and the balance of that address for a Mysterium node with no payout address. | major | 4.0.4 ([#1601](https://github.com/GeiserX/CashPilot/pull/1601)) | Gone on 4.0.4, in Chromium. 3.7.6 still shows it. |
| The upgrade steps did not say to start all services together. Starting only the dashboard failed and left it stopped. | major | The upgrade guide ([#1592](https://github.com/GeiserX/CashPilot/pull/1592)) | The next walker followed the new step, and it worked the first time. |
| The install ended without the dashboard address and the setup token step. | minor | 4.0.3 ([#1594](https://github.com/GeiserX/CashPilot/pull/1594)) | Gone. The walker on 4.0.5 got the address and the command for the token. |
| The API schema left out a field that the call to make somebody an owner needs, and it did not list the role names. | major | 4.0.5 ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | Gone on 4.0.5. The schema has both. |
| The [FAQ](faq.md) told you to delete an unknown account "from the dashboard". That screen does not exist. | major | The manual ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | The page now gives commands. We ran the list, the password reset and the delete on 4.0.5, and all three worked. |
| The [FAQ](faq.md) said that provider logins go only to the service containers. For some providers, the server also signs in with them to read the balance. | major | The manual ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | The page now says so. |
| The [ARM page](arm.md) said that only ProxyLite and ProxyRack have no ARM build. SRBMiner-Multi and most Kryptex Pool miners have none either. | major | The manual ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | The page now names them. |
| The [fleet guide](fleet.md) did not say that a new `CASHPILOT_BIND_ADDR` stops an SSH tunnel to `127.0.0.1`. | major | The manual ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | The page now gives the new tunnel command. |
| For up to a minute after a start of the machine, a Mysterium deploy was refused with a false message that the worker is too old. | minor | 4.0.5 ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | Gone on 4.0.5. The deploy is still refused while the worker starts, and the new text says so. It worked within a minute. |
| The Dashboard said that an earner was "on the host network" when it was not. A healthy but older Mysterium was listed twice under "Needs attention". The isolation check showed a red IPv6 line that the docs call harmless. | minor | 4.0.5 ([#1641](https://github.com/GeiserX/CashPilot/pull/1641)) | All three are gone on 4.0.5. We checked them after an update from 3.7.5. |
| [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) did not mention 3.7.6, and it had no way back from 4.0.4 to 4.0.2 or from 3.7.6 to 3.7.5. | minor | The upgrade guide ([#1630](https://github.com/GeiserX/CashPilot/pull/1630)) | The page now has all three. We ran the step between two 4.0 releases, from 4.0.5 to 4.0.4, and it worked. We did not run the way from 3.7.6 to 3.7.5. |
| The backup command in [Backup and restore](backup-restore.md) named its folder by the date alone. A second backup on the same day deleted the first one. Seen on 4.0.5. | major | The manual ([#1647](https://github.com/GeiserX/CashPilot/pull/1647)) | The name now holds the time, and the command never replaces an earlier backup. We read the new command and did not run it. |
| [Backup and restore](backup-restore.md) and the upgrade guide said to save the Compose file and `.env`, but gave no command. Seen on 4.0.5. | minor | The manual ([#1647](https://github.com/GeiserX/CashPilot/pull/1647)) | Both pages now give one. We ran it twice, and each copy got its own private folder. |
| [UPGRADING.md](https://github.com/GeiserX/CashPilot/blob/main/UPGRADING.md) said that you can go back between the 4.0 releases "up to 4.0.4". It did not name 4.0.5, so the walker did not know whether it could go back. | minor | The upgrade guide ([#1647](https://github.com/GeiserX/CashPilot/pull/1647)) | The page now covers every 4.0 release. We went from 4.0.5 to 4.0.4, and it worked. |
| [Backup and restore](backup-restore.md) said that a schema line at startup tells you whether the data changed. The log of 4.0.5 has no such line. | minor | The manual ([#1647](https://github.com/GeiserX/CashPilot/pull/1647)) | The sentence is gone. The page now points to the upgrade guide. |
| The backup check downloads the 3.7.5 image, and the removal steps left that image. | minor | The manual ([#1647](https://github.com/GeiserX/CashPilot/pull/1647)) | Both pages now give a command that removes it. We did not run it. |
| The removal guide had no Desktop section (F31). | minor | The manual ([#1660](https://github.com/GeiserX/CashPilot/pull/1660)) | The guide now has one. |

### Open

| Finding | Severity | State |
| --- | --- | --- |
| "This month" leaves out what a provider earned between the last reading before a payout and the first one after it. The month can only be too low. The balance is right. 3.7.5 does the same. | major | Changed in 4.0.7 ([#1643](https://github.com/GeiserX/CashPilot/pull/1643)), not replayed yet |
| No screen or command makes a second person an owner, or removes a person. Only the API can. The page that adds a person is not linked from the dashboard. | major | Needs a new screen |
| The 3.7.5 dashboard offers only version 4, so a person who stays on 3.7 finds 3.7.6 only in the upgrade guide or on the releases page. | minor | Planned |
| Remove asks a second question about the data. Its Cancel button keeps the data and goes on with the removal. If you leave at that question, nothing is removed and no message says so. Seen on 4.0.4 and 4.0.5. | minor | Planned |
| Just after sign-in, the Dashboard says "Nothing needs you." for about two seconds, then shows its alerts. Seen on 3.7.6. In six page loads on 4.0.5 we did not see it. | minor | Planned |
| The Honeygain window shows an empty email box although the email is saved. Seen on 4.0.4 and 4.0.5. | minor | Planned |
| After an update of the server and the worker alone, no page says that the socket proxy is still the old version. Seen on 4.0.5. | minor | Planned |
| No button sends a test message to your alert channel. | minor | Not assigned |
| The income file has no row for a provider whose balance did not rise, and the page does not name that provider. | minor | Not assigned |
| The date under the total is the newest reading. It does not say that part of the total is older. The Dashboard names only some of the providers in the total. | minor | Not assigned |
| The first-account form gives its rule for usernames only after it refuses one. Both phone walkers hit the refusal. | minor | Not assigned |
| With no machine connected, Deploy answers "Select at least one box." and gives no link to Fleet. | minor | Not assigned |
| The Monero miner's guide asks for 3 GiB of free memory. The catalog says "nothing special", and the form gave no warning on a machine with 2.7 GB. | minor | Not assigned |
| `/api/earnings/summary` names no currency for its totals. | minor | Not assigned |
| [Configuration](configuration.md) says that "Money waiting" reminders are not in the bell. [Reminders](reminders.md) says that a reminder with a fixed date is. | minor | Not assigned |
| Theme names stay in English in the Spanish menu. | cosmetic | Not assigned |

Where the table names no version, we saw the finding on 4.0.1 or in this manual. We did not check the 4.0.1 ones again on a later version.

### Open from the earlier run

The run of 15 and 16 December walked a build of the 3.x server. Its fixes landed in [#1449](https://github.com/GeiserX/CashPilot/pull/1449) and [#1450](https://github.com/GeiserX/CashPilot/pull/1450). Version 4.0 then replaced that server. We did not check the items below again one by one, so some of them can be gone. The [earlier version of this page](https://github.com/GeiserX/CashPilot/blob/9e1a71df1/docs/user-journeys.md) has all its journeys, results and findings.

| Area | Item | Severity |
| --- | --- | --- |
| Dashboard | The Honeygain guide gave two PayPal fees that do not agree (F04). | major |
| Dashboard | The owner menu and Settings had no link to the [removal guide](uninstall.md) (F21). | minor |
| Dashboard | Only one import can be kept for each service (F79). | minor |
| Dashboard | Forget removed the import drafts but left the separate logins that collection uses (F88). | minor |
| Dashboard | Clearing the electricity price kept EUR as the tariff currency (F89). | minor |
| Dashboard | The watts field accepted "about 20" as 20 without a word (F104). | minor |
| Dashboard | The Honeygain compose export repeated two lines and fixed the device name (F130). | minor |
| Dashboard | After the last worker was removed, Fleet showed no "waiting for it to come back" state (N04). | minor |
| Dashboard | In the accessibility tree, the catalog's Details window was not a dialog. | minor |
| Dashboard | The wizard said "Deploy" where the guide says "Deploy Honeygain". Long sign-up bonuses moved the provider buttons to a new line (F44). On a phone, the language picker touched the brand (F108). | cosmetic |
| API | The Reference section did not list the API schema route (F66), the metrics guide had no example request (F71), and the schema command needed sideways scrolling (F38). | minor |
| Manual | "Keep an encrypted copy" gave a command only for a plain copy of one file. The port and one file had to be restored by hand. | minor |
| Manual | The update steps pulled the images twice. The proxy section did not mention `CASHPILOT_BASE_URL`. | minor |
| Manual | Wide tables and code blocks were cut off at desktop width, and the ARM table hid its Pi column on a phone (F134). | minor |
| Manual | Search kept the old query, and it found the proxy option and the access steps badly (F202, F205). | minor |
| Manual | The optional clean-up table mostly gave checks (F212). | minor |
| Manual | The guide card counted retired services (F35), and the Spanish home page fell back to English (F138). | minor |

## Unverified areas

- Real provider accounts need a person. No walk used one, so real balances, real payouts and claims were not tested. The balances in the walks were made up.
- Every server ran on ARM Linux inside a virtual machine. No walk used an x86-64 server.
- Phones were emulated in Chromium. No real phone and no Safari were used. Firefox was used only for replays of fixes.
- Of the first-round walks on 4.0.1, only the install was walked again, on 4.0.5. On 4.0.4 and 4.0.5 we walked the update and replayed the fixes that the table names.
- No running earner was on the server in the walk from 4.0.4 to 4.0.5.
- We did not press the update button in Settings. We updated the server and the worker with Docker Compose instead.
- The reverse proxy and a path prefix were read in the manual, not run.
- MCP, Home Assistant and Android were not walked.
- Other languages, other themes, other widths and use by keyboard alone were not walked.
- The walkers could not check a backup on their own computer, because the test setup refused the commands.

## What held

- Every new user got from the first page to its own dashboard, on the desktop and on the phone.
- The install, the port change, the backup, the restore from a dead disk and the removal all worked from the manual, within the budget.
- Five updates with running earners kept every earner container, reading, payout, login and node identity.
- The balance total, today's figure, the all-time figure and the distance to each payout minimum were right on the server with known history.
- A second machine joined, ran an earner, came back after a restart and was removed. We found no containers, volumes or images on it afterwards.
- The API scripts started and stopped an earner, and their income total agreed with the server.
- The import brought a money4band setup over and started nothing.
- The look-only partner could not change anything.

## What an agent cannot judge

- How a person feels about the dashboard: trust in the numbers, or worry about sharing the connection.
- How a real screen reader reads the dashboard.
- How the server behaves over weeks, with real earnings, real payouts and many workers.
- Numbers that need real users, such as how many users finish the setup, or where they stop.

## How to walk these journeys again

You can walk these journeys without our test kit.

1. Choose one published version, or one commit. Write it down with the date.
2. Start a fresh server on a Docker host with nothing of CashPilotClub on it. Use a separate host for the self-hoster journeys, because their removal checks look at the whole host.
    - For the current version, follow the README Quick Start.
    - For an earlier 4.0 version, download `docker-compose.yml` and `SHA256SUMS` from [its release](https://github.com/GeiserX/CashPilot/releases) into an empty folder. Open that folder in a terminal.
        1. Check the downloaded file before editing it. Continue only if the command prints `docker-compose.yml: OK`.
            - On Linux, run `grep -E '^[0-9a-f]{64} +docker-compose\.yml$' SHA256SUMS | sha256sum -c -`.
            - On macOS, run `grep -E '^[0-9a-f]{64} +docker-compose\.yml$' SHA256SUMS | shasum -a 256 -c -`.
        2. The `:4.0` tag follows the newest 4.0 release. In `docker-compose.yml`, change all three `drumsergio/` images to the exact version you chose, such as `:4.0.4`.
        3. Create a file named `.env` in the same folder with the line `CASHPILOT_EARNER_SECRETS=file`. This matches the README Quick Start on a fresh install. Run `docker compose up -d`.
    - For either published version, run `docker inspect -f '{{.Name}} {{index .Config.Labels "org.opencontainers.image.version"}}' cashpilot-ui cashpilot-worker cashpilot-socket-proxy` before the tester starts. Each line must end with the version you chose.
    - For a commit, follow the [source build instructions](https://github.com/GeiserX/CashPilot/blob/main/rust/packaging/docker/README.md#build-from-source-with-compose) on the Linux host. Check that the running UI container matches that commit.
3. Give the tester, a person or an agent, only the persona, the goal, the starting state, the done condition, the entry point and the budget. The "Sign-in and account recovery" rows have no brief here. Do not give steps, screen names or known issues.
4. Tell the tester to use made-up logins only, and to run an earner only when it needs no provider account, for a few minutes at most.
5. For each step, the tester logs the action, what they expected, and what they saw, with the exact text.
6. Count the actions. Count each click, fill, key press, page open, and each shell command that reaches the product. Do not count reading.
7. End an attempt when the same action gives no visible change twice. End the goal after a third approach to the same part of it, or at the budget.
8. Score each goal with the outcome words above. When the test setup stopped a goal, write that down and do not count it against the product.
9. Before you fix anything, check each finding against the code at the same version.
10. Walk again with the same briefs after the fixes. Record the old and the new outcome side by side.

If you are a person reading this, please walk one of the journeys above on your own install. Tell us where you paused, guessed, waited, or saw a result you did not trust.
