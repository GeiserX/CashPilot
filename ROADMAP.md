# CashPilotClub Roadmap

This page says what CashPilotClub does today and what comes next. Plans can change, and a version gets no date until it is ready.

**Where it is going:** one open-source app, on your own server, that tracks all the money you earn online, in any country. Today that is the apps and machines that earn for you. Next comes the work you do yourself, such as paid studies, surveys and AI training tasks. [See the plan](#all-the-money-you-earn-in-one-place).

## Principles

- **The catalog decides.** One file per earner drives the dashboard, the install and the documentation.
- **The dashboard never controls Docker directly.** A worker on each machine does that, through a proxy that allows only the actions it needs.
- **Safe defaults.** Earners are fenced off your home network where Docker allows it, and your saved logins are encrypted.
- **You hold the keys and the data.** No service of ours holds your logins or your income history.
- **Your setup keeps working.** The `CASHPILOT_*` settings, the `drumsergio/cashpilot*` images and the `GeiserX/CashPilot` links stay the same.

## v1.x–v3.x — Shipped ✅

**You run passive-income apps on your own machines and see every balance in one dashboard.**

- A catalog of <!-- n:live -->66<!-- /n --> earners. CashPilotClub starts <!-- n:docker -->31<!-- /n --> of them in Docker and reads balances from <!-- n:collectors_live -->21<!-- /n --> providers.
- Earnings history, payout tracking and service health for each machine, in the currency you pick.
- A fence between the earners and your home network, with a check that shows if it works.
- A desktop app, with a Secure VM on Macs with Apple silicon in version 2.3.0, and an Android companion app.
- A Secure VM for a worker on a Linux server with an Intel or AMD processor.
- Connections to Home Assistant, n8n and AI assistants.

## v4.0 — One app in Rust — Shipped ✅

**The server, the workers and the desktop app are now one project in Rust with one version number, and your data moves over.**

- It replaces the Python server and the earlier desktop app. Your history, settings and keys stay. [UPGRADING.md](UPGRADING.md) has the steps.
- It runs on Intel, AMD and Arm machines.
- The `:latest` image tag stays on 3.x for now, so nobody moves to 4.0 by accident.
- Later 4.0.x versions bring back the desktop features that 4.0.0 does not have yet: commands from your server, services through a proxy, backup and restore of a service's data, and deleting old history.

## v4.1 — Browser earners in a fenced container

**Earners that need a browser run in a fenced Docker container, one browser per earner by default, on every system, and you open them from your dashboard.** There is no separate browser VM.

- **Fenced Chrome.** Each browser runs apart from your own browser and is fenced off your home network.
- **Its screen in your dashboard.** You sign in to an earner there, with no extra program and no open port. Your clipboard is never shared by itself.
- **Status at a glance.** The dashboard shows if an extension is installed and signed in, for the extensions it can read.
- **Verified connections.** You can turn on encryption between your server and its workers, where each side checks the other. Opening a browser on another machine needs it.
- **People who only look.** You add and remove them, and reset their passwords, in Settings.
- **Secure VM on Linux** in the desktop app.

## v4.1.1 — Connect machines without network setup

**You pair a machine behind another router with a short-lived code. You open no port.**

- The connection is optional and direct where possible. You can also run your own relay.

## v4.1.x — Firefox and server on Kubernetes

- **Firefox.** You can choose Firefox instead of Chrome for browser earners. An optional helper extension shows the status of earners that Chrome alone cannot report.
- **Helm chart for Kubernetes.** Run the CashPilotClub server on Kubernetes with a Helm chart. It also manages your existing Docker workers.

## v4.2 — Linux desktop apps, first Kubernetes worker and one file for your fleet

**Linux desktop apps run isolated from your computer and apart from your browser sessions, managed like every other service.**

- **Your own sources of income.** This part comes first. You track money from any site or job, with no container ([the plan](#all-the-money-you-earn-in-one-place)).
- **Isolated Linux desktop apps.** A desktop app never shares a place with your browser sessions, and you manage it like every other service.
- **First Kubernetes worker.** A worker on Kubernetes for the simple bandwidth earners, tested on k3s first.
- **One file for your fleet.** You write what should run on each machine, and CashPilotClub keeps it that way. The file holds no passwords or keys.

## v4.2 / v4.3 — Link several servers

**You link your own servers and desktop apps, with no central service in between.**

- You decide what each linked server may see or do, and you can end that at once.
- If one of your servers stops, another one can take over its workers.

## All the money you earn, in one place

**CashPilotClub grows from earning apps and miners to every way you earn money online. It still runs only on your own machines.**

It will also track paid research and studies, surveys and forms, AI training and data labelling, and user testing. Receipt and cashback apps, mobile earning apps, referral rewards and any source you add yourself belong there too.

**What works today**

- CashPilotClub reads your balance from <!-- n:collectors_live -->21<!-- /n --> providers by itself.
- You can record a cash-out by hand for any service in the catalog. It counts in your all-time total.
- A balance that drops counts as a payout only after you confirm it.
- You can download your income as a CSV file or as a file for Koinly ([income export](docs/income-export.md)).

**Before v4.2: more currencies**

- CashPilotClub gets exchange rates for about 155 currencies. Today it has 30, so currencies such as the Kenyan shilling and the Argentine peso are missing.
- A cash-out with an earlier date gets the rate of that day. Today only dollars and coins do.
- You can record a cash-out for a custom service too.

**v4.2: add any source**

- You add a source with a name and a type. It needs no container and no extra machine.
- Adding an amount is as quick as typing a row in a spreadsheet.
- A separate list has ready-made entries for known sites, both worldwide and in one country. You can add your own.
- Each amount is pending, approved or paid, or it is rejected or returned. Pending money has its own figure and does not count as earned.
- CashPilotClub tells you when you can cash out, and when a balance is about to expire. If money does not arrive by the day you expect it, it asks you about it.
- You can enter the time you spent, with the unpaid screening and applications. CashPilotClub then shows what you earned for each hour of work.

**v4.3: import your statements**

- You import files from PayPal, Wise, Stripe Express, Payoneer, Airtm, Prolific and CloudResearch Connect.
- For any other CSV or Excel file, such as one from a local bank or wallet, you choose once what each column means. CashPilotClub remembers it.
- You see every row before it is saved and choose which ones are income.
- One payment counts once, also when it goes from a site to PayPal and then to your bank. You see the full amount, the fees and what was left.
- Gift cards, mobile airtime and points stay apart from cash. You decide what they are worth to you.

**v5.0: one view of everything**

- The first page shows all your sources together. What you earned and what you received are two separate figures.
- If you turn it on, CashPilotClub reads payout emails that you upload, or one mail folder that you choose. It asks you before it counts one.
- You get a summary for your tax year, also when it does not start in January. It is a record and not tax advice.

**Limits that stay**

- CashPilotClub only tracks this money. It does not answer surveys, do tasks or open accounts for you.
- It never asks for your bank, PayPal, Wise or Stripe password, and it does not sign in to survey, study or task sites.
- It shows no expected pay for a source. The figure for each hour comes only from what you entered.
- Casino and sweepstakes sites get no ready-made entry.

## Secure VM — On Linux, macOS and Windows

**Earners run in a virtual machine on your computer, with a fence between it and your home network.**

**What works today**

- **Linux, for a worker:** on an Intel or AMD computer with KVM. You set it up with a command that the Fleet page shows ([how it works](docs/secure-vm.md)). The system inside is Linux.
- **Mac with Apple silicon:** only in desktop version 2.3.0. The system inside is macOS.
- **Windows:** no version has a Secure VM yet. Desktop 4.0 has none on any system yet.

**What is planned next**

- **macOS:** a Secure VM on Macs with Apple silicon is planned again, with no version set yet. It is not decided yet if macOS runs inside it again.
- **Linux:** the desktop app gets it in 4.1.
- **Windows:** planned for the desktop app, with no version set yet.
- Linux as the system inside comes first, on all three.

**Our direction, with no version set**

The goal is a fenced Secure VM on any Linux, macOS or Windows computer, with any of the three systems inside and built with open-source tools. We add the combinations one by one.

**Limits that stay**

- **macOS inside a VM** is allowed only on Apple computers, with at most two such VMs on each Mac. Apple also limits what they are used for ([Apple's licence, sections 2B and 2J](https://www.apple.com/legal/sla/docs/macOSGoldenGate.pdf)).
- **Windows inside a VM** needs its own Windows licence, also on a PC that already has one ([Microsoft's licence, section 2](https://www.microsoft.com/content/dam/microsoft/usetm/documents/windows/11/oem-%28pre-installed%29/UseTerms_OEM_Windows_11_English.pdf)).
- **Providers that forbid virtual machines.** [EarnApp](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers) is an example. CashPilotClub warns you before you deploy such a service, but it does not stop you. The warning does not show if the check before the deploy fails or takes too long. So read the terms of the provider yourself: it can refuse to pay.

## Later, only if people ask

- **VMs on Kubernetes.** Running virtual machine workloads on Kubernetes.

## Mobile — The whole dashboard on iOS and Android

**Status: planned, no version set yet.** Everything the web dashboard shows, on your phone, read from your own server.

- **iOS app, new.** It signs in to your CashPilotClub server and shows your balances, earnings, services, fleet, payouts and alerts. It only follows your server: it runs no earners and watches no other app on the iPhone.
- **Android app, optional full view.** The app keeps watching the earning apps on the phone. Owners who want it can also turn on the full dashboard, with the same content as the web.
- **Same rules as the web.** Your phone talks to your server directly, with no account or service of ours in between, and the sign-in is kept in the phone's secure storage.

## What we promise in every release

- The names of settings, images and links stay compatible when you upgrade.
- Your data is backed up before an upgrade changes it. That backup does not hold your Compose files or settings files, so [save those yourself first](UPGRADING.md#back-up-before-changing-anything).
- We never promise earnings. The dashboard shows what your own accounts and machines report, and the amounts you enter yourself.

The technical details are in [docs/roadmap.md](docs/roadmap.md).
