# Direction and Roadmap

This page records the current CashPilotClub product line and the work that takes it through the 4.x transition. It is written for operators planning an upgrade, so compatibility details are explicit. The longer direction is one self-hosted, open-source app for [all the money you earn online](#all-earned-money), in any country.

## What CashPilotClub is today { #what-cashpilot-is-today }

CashPilotClub is a self-hosted dashboard for passive-income services. A catalog under `services/` is the source of truth for the UI, deployment path, collectors and documentation. The UI schedules work and stores encrypted credentials. One worker per machine owns the Docker socket, talks through `sockguard`, reports an authenticated heartbeat and applies the catalog definition.

The shipped v1.x–v3.x line includes the YAML-driven catalog, mining promoted out of beta, earnings intelligence, per-worker fleet keys, the socket proxy with LAN/Tailscale fence and isolation check, multi-currency, Home Assistant integration and add-on, the MCP server, n8n nodes, the CashPilot-android companion, the Secure VM for workers on x86_64 Linux, and Go/Wails Desktop 2.x, whose version 2.3.0 has the Secure VM on Macs with Apple silicon. The CashPilotClub brand transition covers docs, catalog, stores and companion clients.

Existing automation remains compatible with `CASHPILOT_*` environment variables, `drumsergio/cashpilot*` images and `https://github.com/GeiserX/CashPilot` repository links. These are migration contracts.

## v4.0 — Unified Rust Server, Worker & Desktop

**Status: shipped.** The server, worker and Desktop come from one Rust workspace, under `apps/server`, `apps/worker` and `apps/desktop`, and share one version number. They replace the Python server and worker and the Go/Wails Desktop. The dashboard keeps its HTML, CSS and JavaScript pages, served by the Rust server. Desktop keeps its TypeScript screens on Tauri. `.cpbackup` files remain service identity and volume bundles for service backup and restore. The pre-4.0.0 rollback uses the database snapshot and saved configuration described in [UPGRADING.md](upgrading.md). Release images cover `amd64` and `arm64`, while the `:latest` tag remains frozen on 3.x during the transition. Later 4.0.x versions restore the Desktop 2.x features that 4.0.0 does not have yet: commands from the server, services through a proxy, backup and restore of service data, and history retention.

## v4.1 — Fenced Chrome Desktops, In-App VNC & Pinned Fleet TLS

Managed Chrome runs in a hardened, LAN-fenced Docker container, one browser per earner by default, on every system, with no separate browser VM. Its renderer sandbox stays on through a custom seccomp profile and an optional AppArmor profile. WebRTC local-IP leaks and local file access are blocked, and VNC has no published port. The dashboard embeds an offline `noVNC` viewer. Clipboard auto-sync is off and the viewer has a one-way Type drawer. A probe reads whether an extension is installed and signed in, without remote debugging. Opt-in TLS 1.3 between server and worker pins the key on both sides, on `:8443` and `:8081`, and a remote viewer requires it. Settings gets a Users card to add, remove and reset look-only users. Desktop gets the Linux Secure VM, on KVM.

## v4.1.1 — Zero-Config Mesh

Opt-in `iroh` pairing over QUIC lets a worker or Desktop app behind NAT or CGNAT join a server with a short-lived ticket. It moves to a direct LAN connection when possible, works with a self-hosted relay and uses the existing Ed25519 fleet identity key.

## v4.1.x — Firefox Desktops, Companion Telemetry & Server Helm Chart

A Firefox image joins Chrome as an option, and an optional companion extension reports the status of providers that leave no marker in local storage. A Helm chart runs the CashPilotClub server on Kubernetes and also manages your existing Docker workers.

## v4.2 — Isolated Linux Desktop Apps, First Kubernetes Worker & Declarative Fleet State

[Your own sources of income](#own-sources) ship first in this version, because they need none of the other parts.

Linux desktop apps run isolated from your computer and apart from your browser sessions, managed like every other service. A first Kubernetes worker runs the simple bandwidth earners, tested on k3s first. Desired fleet state is reconciled from `cashpilot-fleet.yml` and SQLite, with no secrets in YAML.

## v4.2 / v4.3 — Multi-Brain P2P Federation

CashPilotClub Web servers and Desktop apps can link over one `iroh` identity without a central server. The authoritative owner signs delta snapshots. Per-peer ACLs support presets, granular scopes and immediate revocation. The server enforces a view-only VNC guard and never puts secrets on the wire. Active-passive worker leases preserve one authoritative owner during failover.

## All the money you earn, in one place { #all-earned-money }

**Direction.** CashPilotClub will track every way a person earns money online, on a server that the same person runs. This adds paid research and studies, surveys and forms, AI training and data annotation, user testing, receipt and cashback apps, mobile earning apps, referrals and custom sources. These sources need no container and no worker. They share one ledger with the containers, nodes and miners that CashPilotClub runs today.

| Area | Works today | Missing |
|---|---|---|
| Sources | Every service in the catalog, and [custom services](custom-services.md) that run a container | A source of your own without a container. A custom service cannot hold earnings or cash-outs |
| Automatic readings | Balances from every provider that has a collector | The other services have no automatic reading |
| Amounts by hand | A cash-out for a catalog service, with its amount, currency, method and date | Money you earned that is not paid yet, a note, the time it took, and a way to edit an entry |
| Totals | Today, this month and the chart come from balance readings. Cash-outs count in the all-time total | Earnings by hand in the daily and monthly figures |
| Imports | Settings from money4band, CashFactory and InternetIncome, and the earnings history of a paired Desktop | Bank and payment statements, and payout emails |
| Values | The dollar value on the day for most amounts, and totals in the currency you pick | Rates beyond the 30 currencies of the European Central Bank list, such as KES, NGN, ARS, PKR, VND and UAH. A rate for a cash-out with an earlier date in a currency such as EUR, because only coins get that rate later |
| Taxes | [Income export](income-export.md) as CSV or for Koinly, on a cash or an accrual basis, for the dates you choose | A summary by tax year, source and type |

### Before v4.2: currencies and custom services { #earned-money-currencies }

- **More currencies.** The server and Desktop move from version 1 to version 2 of [Frankfurter](https://frankfurter.dev/), the free service that gives the rates today. It covers about 155 currencies of the ISO 4217 list. Version 2 also lists metals and coins, and the currency menus leave those out of the normal currencies.
- **Decimals.** Each amount keeps the decimals of its currency: none for the Japanese yen, two for the euro and three for the Kuwaiti dinar.
- **The right date.** CashPilotClub always asks for the rates of a given day and saves the date of each rate. Without a day, version 2 can answer with the date of tomorrow for some currencies.
- **Earlier cash-outs.** A cash-out in any of these currencies gets the rate of the day it was paid, also when you enter it later.
- **Custom services.** They can hold cash-outs, on the server and on Desktop.

### v4.2: sources of your own { #own-sources }

- **Your source.** You create it with a name, a type and a currency.
- **Ready-made entries.** A list of its own, apart from `services/`, has sites that CashPilotClub cannot run. It has worldwide sites and sites for one country, and you can add your own. They do not count as earners in the catalog.
- **Entries.** Each one has a date and an amount, and a note and the time you spent if you want. It goes from pending to approved to paid, or it ends as rejected or returned. Approved and paid entries count as earned, once. Pending money has its own figure.
- **Quick to add.** Adding an entry must be as fast as typing one row in a spreadsheet. Only the source and the amount are required, and the date starts as today.
- **Three values.** CashPilotClub keeps the amount the site credited, the amount that arrived after exchange and fees, and the value for your taxes. The first two keep their own currency, and the third keeps its rate and the source of that rate.
- **Cash-outs.** A cash-out records the money that arrived, and it can pay many entries. If you record only cash-outs for a source, they count as earned on the day they arrive.
- **Reminders.** You set the minimum for a cash-out, the date a balance expires and the day you expect the money. CashPilotClub tells you when you can cash out and when a balance is at risk. After the expected day it asks if the money arrived. Sites need different times: [UserTesting](https://support.usertesting.com/hc/en-us/articles/4405116832019-FAQ-Payments), for example, usually pays 14 days after a test.
- **Pay for each hour.** You can enter all the minutes you spent, with the unpaid screening and applications. Rejected work keeps its time, so it lowers the figure. The figure uses only entries that have a time, and it says how many those are.
- **API.** It takes the same entries, so Home Assistant, n8n or a script can add them.
- **History.** Entries and cash-outs are not deleted after 400 days as balance readings are.

### v4.3: statements, gift cards and points { #earned-money-statements }

- **Known files.** The importer knows the files from PayPal, Wise, Stripe Express, Payoneer, Airtm, Prolific and CloudResearch Connect.
- **Any other CSV or Excel file.** You choose the columns for the date, amount, fee, currency and reference once, and CashPilotClub saves that choice. This makes a local bank, wallet or app work in any country. You can import a payment by SEPA, Pix, UPI, M-Pesa or a coin such as USDT if your bank or wallet gives you such a file.
- **You check first.** The server shows every row before it saves anything, and it does not keep the file. It saves only the rows you mark as income. Importing the same file again adds nothing.
- **One payment, counted once.** A reward can go from a site to PayPal and then to your bank. CashPilotClub links these steps to the entry they pay, with the full amount, each fee and what was left. A refund or a reversal joins the same payment. A row that looks like a cash-out you already have becomes a question, also when a fee makes the amounts differ.
- **Gift cards, mobile airtime and points.** They stay apart from cash in every total. A gift card or airtime keeps its face value and the value you give it. Points have no money value until you set one.

### v5.0: one view, payout emails and the tax year { #earned-money-one-view }

- **First page.** It shows all sources together. Earned and received are two figures, and CashPilotClub never adds one to the other.
- **Payout emails.** You upload an `.eml` file, or you let CashPilotClub read one mail folder that you choose. It can only read that folder. It starts with the reward emails of Tremendous, which [Respondent](https://help.respondent.io/en/articles/12552519-participant-incentive-payments-getting-paid-on-respondent-timelines-currencies-how-to-redeem) and [PlaytestCloud](https://players.playtestcloud.com/article/118-rewards-a-summary) use. Other sites send their own emails, and those come one by one. An email can be forged, so each one becomes a question and never counts by itself.
- **Tax year.** The summary groups income by source and type. You set the day your tax year starts, for example 6 April in the UK. Each amount you received has the exchange rate of the day it arrived.
- **No form is not the same as no tax.** Some platforms report payments to a tax office, under rules such as [DAC7](https://taxation-customs.ec.europa.eu/taxation/tax-transparency-cooperation/administrative-co-operation-and-mutual-assistance/dac7_en) in the EU. In the US, [Form 1099-NEC](https://www.irs.gov/instructions/i1099mec) and [Form 1099-K](https://www.irs.gov/instructions/i1099k) are required only above a limit, and the limits change. The [IRS says](https://www.irs.gov/newsroom/the-working-families-tax-cuts-what-gig-economy-workers-should-know) that you must report all income, also when no form arrives. The summary shows what CashPilotClub saw and is not tax advice.

### Limits that stay { #earned-money-limits }

- CashPilotClub only tracks this money. It does not answer surveys, do tasks or open accounts.
- It never asks for a bank, PayPal, Wise or Stripe password, and no third party connects your bank for it.
- It does not sign in to survey, study or task sites from your server, and it has no browser extension for them. Some of these sites block or restrict people who use a VPN or a proxy, such as [Prolific](https://participant-help.prolific.com/en/articles/445054-vpn-guidance) and [Mercor](https://talent.docs.mercor.com/policies/account-security-conduct). A sign-in from a server could put your account at risk.
- It shows no expected pay for a source.
- Casino and sweepstakes sites get no ready-made entry.

## Secure VM — hosts and guests { #secure-vm-hosts-and-guests }

A Secure VM puts earners in a virtual machine, with a fence between it and your home network. The host is your computer. The guest is the system inside the VM.

| Host | Works today | Planned next |
|---|---|---|
| Linux, x86_64 with KVM | A worker in a Linux guest, set up with a command on the host ([The Secure VM on Linux](secure-vm.md)) | The same VM from Desktop, in 4.1 |
| macOS, Apple silicon | A macOS guest, in Desktop 2.3.0 only | Planned again, with no version set. It is not decided yet if the macOS guest returns |
| Windows | Nothing yet | Planned for Desktop, with no version set |

Desktop 4.0 has no Secure VM yet, on any host.

**Direction, with no version set.** The goal is a fenced Secure VM on any host with any guest (Linux, macOS or Windows), built with open-source tools. Linux guests on all three hosts come first, and the other combinations follow over time. The Mac Secure VM is not there yet: it uses Tart, whose [licence](https://github.com/cirruslabs/tart/blob/main/LICENSE) lets you read and use the code but is not an open-source licence.

**Limits that stay:**

- **macOS guests.** [Apple's macOS licence](https://www.apple.com/legal/sla/docs/macOSGoldenGate.pdf) allows macOS only on Apple computers (section 2J). On a Mac that already runs macOS it allows at most two more copies in virtual machines (section 2B). They are for software development, testing, macOS Server or personal, non-commercial use, and not for relay services.
- **Windows guests.** [Microsoft's Windows 11 licence](https://www.microsoft.com/content/dam/microsoft/usetm/documents/windows/11/oem-%28pre-installed%29/UseTerms_OEM_Windows_11_English.pdf) covers one installation on one device, physical or virtual (section 2). A Windows guest needs a licence of its own.
- **Providers.** Some providers forbid virtual machines. [EarnApp](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers) is an example. CashPilotClub warns you before you deploy such a service, but it does not stop you. The warning does not show if the check before the deploy fails or takes too long. So read the terms of the provider yourself: it can refuse to pay.

## Later, only if people ask

VMs on Kubernetes will follow only if operators ask for them.

## Mobile — The whole dashboard on iOS and Android

**Status: planned, no version set yet.** You will be able to check everything the web dashboard shows from your phone. A new iOS app signs in to your CashPilotClub server and shows balances, earnings, services, fleet, payouts and alerts. It only follows your server: it runs no earners and watches no other app on the iPhone. The Android app keeps watching the earning apps on the phone and gains an optional full view with the same content as the web. Both talk to your server directly, with no account or service of ours in between, and keep the sign-in in the phone's secure storage.

## Backup, migration and trust boundaries

The worker creates and verifies encrypted `.cpbackup` bundles. Passphrase mode keeps the passphrase transient and performs encryption on the worker holding the volume. Public-key mode lets the worker encrypt to an operator-supplied public key without receiving the private key. Neither mode stores a passphrase or private key, and neither mode uploads a bundle to a third party. The private key never leaves the owner's machine. A restore is accepted only after the bundle is verified and the target volume is checked before the service starts.

## What we will not build { #g-what-we-will-not-build }

CashPilotClub remains self-hosted. It will not become a hosted service that holds users’ keys, a key-recovery service, or an automatic multi-account setup. It will not do surveys or paid tasks for you, and it will not ask for the password of your bank or payment account. The operator keeps the secrets and controls every destination.

## Operating principles

- The user holds the keys and controls every destination.
- Irreversible operations require an explicit, understandable confirmation.
- The catalog is checked against provider evidence and reports uncertainty honestly.
- Earnings shown are readings from the user's own accounts and workers, or amounts the user enters, with no promised rate.
- Compatibility names remain stable through the 4.0.0 transition.

The short version, with the catalog counts, is [ROADMAP.md](https://github.com/GeiserX/CashPilot/blob/main/ROADMAP.md).
