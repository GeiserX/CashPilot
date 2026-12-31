# CapaCloud

> **Category:** GPU Compute | **Status:** Beta
>
> **Website:** [CapaCloud](https://www.capa.cloud/join?code=GPU-CTMYWQC)
>
> <small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

## Description

CapaCloud is a GPU cloud marketplace run by CapaCloud Corp (Wyoming, USA). It rents whole NVIDIA GPUs by the minute at one published price per GPU model. Only the Community tier is open during the beta, and we have not verified a host payout yet. Hosts install CapaCloud's own agent on a dedicated Ubuntu desktop.

## Before you start

Read the [CapaCloud Provider Terms](https://www.capa.cloud/legal/provider-terms) and the [Ban and Appeal Policy](https://www.capa.cloud/legal/bans-and-appeals) before you install the agent.

### Use a dedicated machine

While a machine is listed, you must use it only for CapaCloud rentals (Provider Terms 7). Do not run other earning apps or a CashPilotClub worker on it. Keep CashPilotClub on a separate box.

You can pause a machine at any time. A running rental finishes first.

### Requirements

| Requirement | Value |
|-------------|-------|
| GPU | NVIDIA desktop GPU on the rate card. AMD, Intel Arc and Apple silicon are not supported |
| Operating system | Ubuntu 22.04, 24.04 or 26.04 on 64-bit x86 (amd64). Windows is planned with no date |
| Free disk space | At least 100 GB |
| Virtualization | VT-x or AMD-V turned on in the BIOS |
| IOMMU | VT-d or AMD-Vi turned on in the BIOS. This setting lets the rental VM use the GPU directly |
| Display | The listed GPU must not drive a monitor. Use motherboard graphics or a second GPU |
| Computer | Desktop. Laptops usually fail the checks |
| Checks before listing | Compatibility check, benchmark and a 2-hour burn-in with at least 95% uptime |
| Residential IP | Not required |

You must be 18 or older, or the age of majority where you live if that is higher. Each person can have one account. You cannot be located in, or be a resident or national of, a country or region under comprehensive US sanctions ([Terms of Service](https://www.capa.cloud/legal/terms) 2.1, 2.2).

### Keep other software away from rental files

Exclude the rental directory from every backup, antivirus and file-indexing tool. CapaCloud's installer does this for common tools and warns you when it cannot (Provider Terms 4.4).

CapaCloud puts decoy files, a decoy console and decoy credentials on your machine for every rental. It bans your account automatically and permanently, without prior human review, in these cases (Provider Terms 4.2):

- Anything except the CapaCloud agent reads the contents of the decoy disk image.
- Someone connects to the decoy console.
- A decoy credential from your machine is used anywhere.

Listing the directory does not trigger a ban. Reading the contents of the decoy image does, whatever software does it.

A ban stops all your rentals, removes all your machines and freezes your earnings. It also covers your email address, verified identity, bank account, payment card and GPU serial numbers. You have 14 days from the ban to file one appeal. CapaCloud answers within 5 business days. You lose the frozen earnings if you file no appeal in that time, or if CapaCloud refuses it (Ban and Appeal Policy 4.3, 5).

Other signs of snooping or tampering suspend the account and freeze its earnings until CapaCloud reviews the evidence. Examples are reading the VM's memory, or stopping the agent during a rental (Provider Terms 4.3).

### Monitoring by the agent

The agent runs with administrator rights and updates itself from signed releases (Provider Terms 2.4). While the machine is listed, the agent monitors:

- the processes that open rental files, disk images, VM memory and network interfaces
- the kernel modules that load
- changes to the agent, the VM software and the guest image
- log-ins

It sends records of these events to CapaCloud, including process and user names (Provider Terms 3.1). You must tell anyone else who uses the machine about this monitoring (Provider Terms 3.2).

### Unpaid test rentals

CapaCloud can run test rentals on your GPU for up to 4 hours per GPU each calendar month (Provider Terms 5). They look like ordinary rentals, and you are not paid for them. Your provider page marks each one as security testing when its 7-day hold ends. A real renter who launches on your machine ends a running test at once.

### Renters' network traffic

Renters have outbound internet access inside the rental VM ([Renter Terms](https://www.capa.cloud/legal/renter-terms) 1.1). They connect over SSH through CapaCloud's gateway.

**Outbound traffic uses your own internet connection.** Websites see your IP address. The traffic does not go through a CapaCloud tunnel ([CapaCloud's page for hosts](https://www.capa.cloud/gamers)). A complaint about a renter's traffic can reach you or your internet provider. You are responsible for following your internet provider's terms, so read them before you list a GPU (Provider Terms 1.1).

The firewall on your machine blocks port 25 and private network ranges, so renters cannot send email through port 25 or reach your home network. Three blocked-network, port-scanning, email or sandbox-probing events within 10 minutes stop the rental. The renter is then suspended until CapaCloud reviews the evidence (Renter Terms 5.2).

## Rates and payouts

CapaCloud sets one hourly rate in USD for each GPU model and bills it by the minute. This is rate card v2026.4:

| GPU | Price per hour | Host share | Host share with a promo code |
|-----|----------------|------------|------------------------------|
| RTX 3090 (24 GB) | $0.22 | 70% | 75% |
| RTX 4090 (24 GB) | $0.44 | 80% | 83% |
| RTX 5090 (32 GB) | $0.69 | 80% | 83% |
| L40S (48 GB) | $0.89 | 80% | 83% |
| A100 80GB (limited) | $1.49 | 80% | 83% |
| H100 80GB (limited) | $1.99 | 80% | 83% |

CapaCloud also names the RTX 3060 and RTX 4070 as low-end GPUs, with a 70% share. Those two models have no published hourly rate on this rate card.

You are paid only for rented minutes, rounded down to the cent on each rental's total. An idle GPU earns nothing, and no income is guaranteed. CapaCloud can change the host share for future rentals with 14 days' notice by email (Provider Terms 6.2).

| Payout | Value |
|--------|-------|
| Hold | 7 days after each rental ends |
| Release | After the hold, if no security event or dispute about that rental is open |
| Frequency | Weekly |
| Method | Your bank account, through Stripe Connect |
| Minimum | None for hosts |

A rental with an open dispute can stay on hold for longer. CapaCloud says that it pays you in your own currency. Stripe's own fees and timelines apply.

You choose the country of your bank account from a fixed list of countries that Stripe supports. India is not on the list yet. Check that your country is supported before you install the agent.

Before the first payout, you must complete Stripe Connect onboarding with your identity, bank account and tax details (Provider Terms 2.1).

## Setup instructions

### 1. Open the link with the promo code

Open the [CapaCloud join page](https://www.capa.cloud/join?code=GPU-CTMYWQC). It shows the promo code `GPU-CTMYWQC`. Press **Use this code and continue**, then sign in with your email address and the 6-digit code that CapaCloud sends. The sign-in page creates new accounts, although section 2.5 of the Terms of Service still describes an invitation period before general launch.

<small>Referral link: the CashPilotClub maintainer may earn a commission from it.</small>

With this code, you keep 83% instead of 80% on a high-end GPU, and 75% instead of 70% on a low-end GPU. You keep that share for as long as the GPU stays on CapaCloud.

Two rules decide whether the code counts:

- **Same browser:** the button remembers the code for 30 days, in that browser only. If you switch to another browser or device, open the [join page](https://www.capa.cloud/join?code=GPU-CTMYWQC) again there and press the button. As a backup, you can type `GPU-CTMYWQC` yourself.
- **New GPU:** the code works only for a GPU that was never registered on CapaCloud before, by you or anyone else (Provider Terms 6.7).

### 2. Add your GPU and check the code

Add the GPU on **My machines**. Before you continue, look at the **Promo code (optional)** field. It already holds `GPU-CTMYWQC` if you opened the join page in this browser. If it is empty, open the join page here or type the code, because you cannot add it later. Your provider page shows whether the code was accepted.

### 3. Install the agent and pass the checks

Install CapaCloud's agent on the dedicated machine from your CapaCloud account. Then pass the compatibility check, the benchmark and the 2-hour burn-in, and complete Stripe Connect onboarding.

CashPilotClub cannot deploy CapaCloud, because the catalog has no Docker image for it. Its row in **Catalog** shows **Visit** instead of **Add**. We found no public host earnings API, so CashPilotClub does not read your CapaCloud earnings. Check them on your CapaCloud provider page.
