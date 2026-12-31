# Provider ratings

Every provider CashPilotClub can run or track gets a letter grade. We ask the same ten questions about each provider. We use its terms, help pages and replies to users, patterns in user reports, and our own experience running the service and cashing out. When the only available citation is an alternate sign-up page, we keep the evidence and omit the link.

Nobody types a grade. Each provider's entry in the catalog records a verdict per question (good, fair, poor or unknown) with the cons and pros behind it, and the code turns those verdicts into the letter. The entry has no field for a grade or an override, and a catalog entry that tries is shown as not rated and fails our checks. The web app and CashPilot-Desktop both show the grade, computed from the same published method.

## How to read a grade

A grade is our reading of the evidence, so it is a bit subjective: someone weighing the same sources could reasonably give a different grade. Treat it as a guide and read the cons.

- **A**: the top tier, 90% of the score or more.
- **B**: the provider does most things well and the evidence says so. Still read the cons.
- **C**: real drawbacks, or too little evidence to say more.
- **D**: serious drawbacks, or most of the criteria could not be checked.
- **F**: the evidence we have is poor, or almost nothing could be checked. The "Unchecked" column tells the two apart: a low grade with many unchecked criteria means "we could not verify this provider", not "we found it bad".

**Unknown is not a pass.** When we could not find evidence either way, the verdict is unknown and it scores the same as poor. With four or more unknowns a provider can score at most 12 of 20 (60%), so its score alone keeps it at C or below. The thin-evidence ceiling at C says the same thing as a rule, so it still holds if the points ever change. New and token-based projects often land at D or F this way: that says how little can be verified about them, which is itself worth knowing before you hand one your connection.

## Which complaints count

Review sites collect plenty of single angry posts. One post is not evidence. A con from user reports needs a pattern: at least three reviewers or posters describing the same specific problem, or two backed by an independent second source. Fewer than that, and the verdict stays unknown with a note saying what we found. A provider's own reply that confirms the rule behind a ban counts as the provider's word. Every con and pro shows the date we checked it, because review pages change.

The fit criterion grades what the provider allows. When you set up the provider yourself, the criterion note describes how. Our first-hand evidence comes from [our payout and support records](research/our-payouts.md).

## Disputing a grade

If a con is wrong or out of date, open an issue at https://github.com/GeiserX/CashPilot/issues with a source that shows it. A grade changes only when a verdict changes, and a verdict changes only on evidence. That applies to providers too.

<!-- BEGIN GENERATED: ratings -->

## The criteria

| Criterion | The question | Good | Fair | Poor |
|---|---|---|---|---|
| Payout record | Do payouts arrive, and on time? | Payouts arrive, shown by our own payout or by many matching user reports, and reports of late or missing ones are rare. | Payouts arrive, but there is a repeated pattern of delays or of payouts held for review. | Repeated, specific reports of payouts that never arrived, or the provider stopped paying. |
| Payout terms | How high is the minimum, which methods are there, what are the fees, and does a balance expire? | A low minimum, a common method such as PayPal or bank transfer, small fees and no expiry. | One of these is a real obstacle, such as a high minimum, crypto only, a large fee or an expiring balance. | Several of them at once, or terms that let the provider keep a balance you earned. |
| Account safety | Do accounts get banned, and is the balance confiscated, especially at cash-out? | Bans are rare and follow a stated rule; a banned account keeps or is paid its balance. | The terms let the provider keep the balance of a banned account, but there is no repeated pattern of it. | A repeated pattern of accounts banned at or near cash-out with the balance kept. |
| Fit with how CashPilotClub runs it | Do the terms allow running it the way CashPilotClub does, in a container on a home server? | Containers or servers are allowed, or the official client is a container image. | The terms allow containers with conditions such as one device per IP, or the provider gives no clear guidance on servers or containers. | The terms forbid containers, virtual machines or servers. |
| Traffic transparency | Does the provider say who buys the traffic or the work, and how buyers are vetted? | It names the kind of buyers, states what they may not do, and describes how it checks them. | It names the use in general terms, without saying how buyers are checked. | It does not say who uses your connection or machine. |
| Privacy | What leaves your machine, and can anyone check what the client does? | The client is open source, or the provider publishes exactly what it collects and it is little. | A privacy policy covers it, but the client is closed and the data collected is broad. | The data collected is excessive, or the provider has had a data incident it handled badly. |
| Identity checks | What do you hand over to get paid, such as a phone number, an ID document or tax details? | An email address and a payout address are enough. | A phone number, a payment processor's own checks, or a tax form for larger amounts. | A government ID or selfie is required before any payout. |
| Support | Are support tickets answered? | Tickets are answered, including ours, and reports of being ignored are rare. | Answers come, but slowly, or only through a community channel. | A repeated pattern of tickets left unanswered, often while a payout is held. |
| Earnings realism | How do advertised earnings compare with what one home IP actually makes? | The provider's claims match what we and other users measure. | Claims are optimistic, or earnings depend heavily on location and are small for most. | Advertised earnings are far above what users report, or rewards are in a token with no settled value. |
| Longevity | Is there a named company, how long has it run, and has it shut down or rebranded before? | A named legal entity, several years of operation and no history of shutdowns or rebrands. | A named entity but under three years running, or a past rebrand or relaunch. | No named entity, or a history of shutdowns, or a token or program that was wound down. |

Each verdict scores points: good 2, fair 1, poor 0, unknown 0. Unknown scores the same as poor, so a provider we could not check is graded as cautiously as one with bad evidence.

| Grade | Share of the maximum score |
|---|---|
| A | 90% or more |
| B | 75% or more |
| C | 55% or more |
| D | 35% or more |
| F | 0% or more |

Ceilings, applied whatever the score:

- **Capped at B.** The provider forbids running its software in a container, so CashPilotClub has to run it another way. That caps the grade at B.
- **Capped at D.** A poor payout record or poor account safety caps the grade at D, because getting paid is the point.
- **Capped at C.** Four or more criteria could not be checked, so the grade is capped at C for thin evidence.

What evidence a con or pro can use:

- `terms`: The provider's own terms, help centre or documentation.
- `provider_reply`: The provider's own reply to a user, for example on a review site.
- `our_experience`: What happened when we ran it or cashed out, written up in this repo.
- `user_reports`: A pattern in user reports, never a single complaint. At least three reviewers or posters describing the same specific problem, or two backed by an independent second source. An aggregate summary written by the review site counts as one source.
- `press`: A news article, a court record or a public filing.

## All providers

<div class="ratings-summary" markdown>

| Provider | Grade | Score | Unchecked | Worst con | Reviewed |
|---|:---:|:---:|:---:|---|---|
| <a href="#kryptex-xmr">Kryptex Pool (Monero)</a> | B | 15 of 20 | 1 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-12-03 |
| <a href="#earnapp">EarnApp</a> | C | 13 of 20 | 0 | <span class="ratings-con" title="EarnApp&#x27;s help centre says installing it in Docker containers, virtual machines, hosting services or home servers is strictly prohibited, which is how CashPilotClub runs it.">EarnApp's help centre says installing it in Docker containers, virtual machines, hosting services or home servers is strictly prohibited, which is how CashPilotClub runs it.</span> | 2026-12-03 |
| <a href="#kryptex-etc">Kryptex Pool (Ethereum Classic)</a> | C | 13 of 20 | 1 | <span class="ratings-con" title="Kryptex says mining Ethereum Classic on graphics cards is useless because of the network&#x27;s high difficulty.">Kryptex says mining Ethereum Classic on graphics cards is useless because of the network's high difficulty.</span> | 2026-12-09 |
| <a href="#kryptex-pearl">Kryptex Pool (Pearl)</a> | C | 13 of 20 | 2 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-12-03 |
| <a href="#kryptex-quantus">Kryptex Pool (Quantus)</a> | C | 13 of 20 | 2 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-12-03 |
| <a href="#swarm-bee">Swarm (Bee)</a> | C | 13 of 20 | 1 | <span class="ratings-con" title="Requires a non-refundable 10 xBZZ stake plus xDAI gas on Gnosis Chain, and pays in xBZZ only.">Requires a non-refundable 10 xBZZ stake plus xDAI gas on Gnosis Chain, and pays in xBZZ only.</span> | 2026-12-03 |
| <a href="#kryptex-ergo">Kryptex Pool (Ergo)</a> | C | 12 of 20 | 2 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-12-03 |
| <a href="#kryptex-ravencoin">Kryptex Pool (Ravencoin)</a> | C | 12 of 20 | 2 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-12-03 |
| <a href="#kryptex-xelis">Kryptex Pool (Xelis)</a> | C | 12 of 20 | 2 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-12-03 |
| <a href="#mysterium">MystNodes</a> | C | 12 of 20 | 3 | <span class="ratings-con" title="About 21% of every settlement goes in fees, the 20% Hermes fee plus a transaction fee, and earnings are paid in the MYST token.">About 21% of every settlement goes in fees, the 20% Hermes fee plus a transaction fee, and earnings are paid in the MYST token.</span> | 2026-12-03 |
| <a href="#packetstream">PacketStream</a> | C | 12 of 20 | 0 | <span class="ratings-con" title="Trustpilot notes PacketStream has not replied to negative reviews; reviewers report unanswered emails.">Trustpilot notes PacketStream has not replied to negative reviews; reviewers report unanswered emails.</span> | 2026-12-03 |
| <a href="#sia-hostd">Sia (hostd)</a> | C | 12 of 20 | 2 | <span class="ratings-con" title="Earnings are Siacoin in your own wallet: there is no payout to a bank, so you sell on an exchange yourself.">Earnings are Siacoin in your own wallet: there is no payout to a bank, so you sell on an exchange yourself.</span> | 2026-12-03 |
| <a href="#bytelixir">Bytelixir</a> | C | 11 of 20 | 1 | <span class="ratings-con" title="The app license prohibits installation on hosting services, including home servers.">The app license prohibits installation on hosting services, including home servers.</span> | 2026-12-03 |
| <a href="#earnfm">Earn.fm</a> | C | 11 of 20 | 2 | <span class="ratings-con" title="A $15 minimum, a $1 to $3 fee on USDT, and a bank wire only from $1,000.">A $15 minimum, a $1 to $3 fee on USDT, and a bank wire only from $1,000.</span> | 2026-12-03 |
| <a href="#ocean">OCEAN</a> | C | 11 of 20 | 3 | <span class="ratings-con" title="Paid in Bitcoin only, and nothing is paid on-chain until your balance reaches 0.01048576 BTC.">Paid in Bitcoin only, and nothing is paid on-chain until your balance reaches 0.01048576 BTC.</span> | 2026-12-03 |
| <a href="#proxybase">ProxyBase</a> | C | 11 of 20 | 2 | <span class="ratings-con" title="ProxyBase switched peer clients in 2026 and shut the old backend, so containers on the old image kept running and stopped earning.">ProxyBase switched peer clients in 2026 and shut the old backend, so containers on the old image kept running and stopped earning.</span> | 2026-12-04 |
| <a href="#vast-ai">Vast.ai</a> | C | 11 of 20 | 2 | <span class="ratings-con" title="A host earns only while rented, and Vast&#x27;s own figures for a consumer GPU depend on rental type and reliability score.">A host earns only while rented, and Vast's own figures for a consumer GPU depend on rental type and reliability score.</span> | 2026-12-03 |
| <a href="#honeygain">Honeygain</a> | D | 12 of 20 | 0 | <span class="ratings-con" title="Three Trustpilot reviewers, on 10 November, 16 December and 21 December 2026, report that Honeygain suspended or blocked their account when they went to withdraw, and that they did not get the money.">Three Trustpilot reviewers, on 10 November, 16 December and 21 December 2026, report that Honeygain suspended or blocked their account when they went to withdraw, and that they did not get the money.</span> | 2026-12-25 |
| <a href="#flux">Flux</a> | D | 10 of 20 | 3 | <span class="ratings-con" title="The smallest node tier needs 1,000 FLUX locked as collateral.">The smallest node tier needs 1,000 FLUX locked as collateral.</span> | 2026-12-03 |
| <a href="#kryptex-quai">Kryptex Pool (Quai)</a> | D | 10 of 20 | 3 | <span class="ratings-con" title="Kryptex resets unpaid direct-wallet earnings after 90 days without mining to that wallet.">Kryptex resets unpaid direct-wallet earnings after 90 days without mining to that wallet.</span> | 2026-12-03 |
| <a href="#kryptex-tari-cuckaroo29">Kryptex Pool (Tari Cuckaroo29)</a> | D | 10 of 20 | 3 | <span class="ratings-con" title="Kryptex lists crypto and Volet for account payouts. Conventional bank or PayPal payouts are absent from its fee schedule.">Kryptex lists crypto and Volet for account payouts. Conventional bank or PayPal payouts are absent from its fee schedule.</span> | 2026-12-03 |
| <a href="#kryptex-tari-randomx">Kryptex Pool (Tari RandomX)</a> | D | 10 of 20 | 3 | <span class="ratings-con" title="Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost.">Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost.</span> | 2026-12-04 |
| <a href="#salad">Salad</a> | D | 10 of 20 | 1 | <span class="ratings-con" title="Salad requires written permission to run its earning app in a virtual machine or emulator.">Salad requires written permission to run its earning app in a virtual machine or emulator.</span> | 2026-12-03 |
| <a href="#sentinel-dvpn">Sentinel dVPN</a> | D | 10 of 20 | 3 | <span class="ratings-con" title="Payments are in the P2P token, and 20% of every bandwidth payment goes to stakers rather than the node host.">Payments are in the P2P token, and 20% of every bandwidth payment goes to stakers rather than the node host.</span> | 2026-12-03 |
| <a href="#trees-app">Trees App</a> | D | 10 of 20 | 1 | <span class="ratings-con" title="Each withdrawal pays a processing fee that is not fixed and depends on the method and region.">Each withdrawal pays a processing fee that is not fixed and depends on the method and region.</span> | 2026-12-09 |
| <a href="#capacloud">CapaCloud</a> | D | 9 of 20 | 2 | <span class="ratings-con" title="If any software except the agent (such as a backup, antivirus or indexing tool) reads the decoy disk image in the rental directory, the account is banned permanently without prior human review. Frozen earnings are forfeited if no appeal is filed within 14 days or the appeal is refused.">If any software except the agent (such as a backup, antivirus or indexing tool) reads the decoy disk image in the rental directory, the account is banned permanently without prior human review. Frozen earnings are forfeited if no appeal is filed within 14 days or the appeal is refused.</span> | 2026-12-31 |
| <a href="#ebesucher">Ebesucher</a> | D | 9 of 20 | 2 | <span class="ratings-con" title="The terms let eBesucher freeze earnings or reclaim paid credits if it finds a rule violation.">The terms let eBesucher freeze earnings or reclaim paid credits if it finds a rule violation.</span> | 2026-12-03 |
| <a href="#golem">Golem Network</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="Golem pays only in GLM. It documents payments on Polygon and Ethereum.">Golem pays only in GLM. It documents payments on Polygon and Ethereum.</span> | 2026-12-03 |
| <a href="#herominers-kas">HeroMiners Kaspa</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="The pool charges a 0.9% fee and holds payouts until your threshold is reached.">The pool charges a 0.9% fee and holds payouts until your threshold is reached.</span> | 2026-12-03 |
| <a href="#herominers-prl">HeroMiners Pearl</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="The pool charges a 1% fee and holds payouts until your threshold is reached.">The pool charges a 1% fee and holds payouts until your threshold is reached.</span> | 2026-12-30 |
| <a href="#herominers-quantus">HeroMiners Quantus</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="The pool charges a 1% fee and holds payouts until your threshold is reached.">The pool charges a 1% fee and holds payouts until your threshold is reached.</span> | 2026-12-30 |
| <a href="#kryptex-conflux">Kryptex Pool (Conflux)</a> | D | 9 of 20 | 3 | <span class="ratings-con" title="Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost.">Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost.</span> | 2026-12-04 |
| <a href="#kryptex-nexa">Kryptex Pool (Nexa)</a> | D | 9 of 20 | 3 | <span class="ratings-con" title="Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost.">Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost.</span> | 2026-12-04 |
| <a href="#onocoy">onocoy</a> | D | 9 of 20 | 3 | <span class="ratings-con" title="Station rewards are claimed as ONO through a connected Solana wallet.">Station rewards are claimed as ONO through a connected Solana wallet.</span> | 2026-12-03 |
| <a href="#srbminer-multi">SRBMiner-Multi (GPU mining)</a> | D | 9 of 20 | 3 | <span class="ratings-con" title="The miner keeps 2% of hashing time on Pearl and 0.85% on Zano and Ravencoin.">The miner keeps 2% of hashing time on Pearl and 0.85% on Zano and Ravencoin.</span> | 2026-12-03 |
| <a href="#traffmonetizer">Traffmonetizer</a> | D | 9 of 20 | 1 | <span class="ratings-con" title="Trustpilot rates it 1.9; reviewers from 2023 to November 2026 report payouts pending for weeks, or marked completed with no matching transaction.">Trustpilot rates it 1.9; reviewers from 2023 to November 2026 report payouts pending for weeks, or marked completed with no matching transaction.</span> | 2026-12-03 |
| <a href="#urnetwork">URnetwork</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="URnetwork was formerly BringYour; its archived whitepaper carries the old name.">URnetwork was formerly BringYour; its archived whitepaper carries the old name.</span> | 2026-12-03 |
| <a href="#xmrig">XMRig (Monero CPU mining)</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="A payout requires enough XMR to meet your pool threshold.">A payout requires enough XMR to meet your pool threshold.</span> | 2026-12-03 |
| <a href="#anyone-protocol">Anyone Protocol</a> | D | 8 of 20 | 3 | <span class="ratings-con" title="A relay earns nothing unless 100 ANYONE is locked for it for at least 180 days, and each reward claim is signed in your wallet.">A relay earns nothing unless 100 ANYONE is locked for it for at least 180 days, and each reward claim is signed in your wallet.</span> | 2026-12-03 |
| <a href="#bitping">Bitping</a> | D | 8 of 20 | 4 | <span class="ratings-con" title="Withdrawals are paid in Solana (SOL), to an address you type into each request.">Withdrawals are paid in Solana (SOL), to an address you type into each request.</span> | 2026-12-03 |
| <a href="#grass">Grass</a> | D | 8 of 20 | 2 | <span class="ratings-con" title="Rewards come only through airdrop seasons. Long-running node operators reported small season 2 estimates.">Rewards come only through airdrop seasons. Long-running node operators reported small season 2 estimates.</span> | 2026-12-03 |
| <a href="#nosana">Nosana</a> | D | 8 of 20 | 4 | <span class="ratings-con" title="Each host must lock a NOS stake sized to its GPU&#x27;s hourly price.">Each host must lock a NOS stake sized to its GPU's hourly price.</span> | 2026-12-04 |
| <a href="#proxybase-xyz">ProxyBase Markets</a> | D | 8 of 20 | 5 | <span class="ratings-con" title="Payouts are USDC on Tempo Chain, to any EVM address whose key you hold.">Payouts are USDC on Tempo Chain, to any EVM address whose key you hold.</span> | 2026-12-03 |
| <a href="#proxyrack">ProxyRack</a> | D | 8 of 20 | 4 | <span class="ratings-con" title="ProxyRack can withhold accrued Peer Program earnings if you break its device-limit or single-account rules.">ProxyRack can withhold accrued Peer Program earnings if you break its device-limit or single-account rules.</span> | 2026-12-03 |
| <a href="#storj">Storj</a> | D | 8 of 20 | 2 | <span class="ratings-con" title="CoinDesk reported on 27 July 2026 that Storj Labs had filed for Chapter 11 bankruptcy protection.">CoinDesk reported on 27 July 2026 that Storj Labs had filed for Chapter 11 bankruptcy protection.</span> | 2026-12-03 |
| <a href="#theta-edge">Theta Edge Node</a> | D | 8 of 20 | 5 | <span class="ratings-con" title="Theta pays Edge Node operators in TFUEL.">Theta pays Edge Node operators in TFUEL.</span> | 2026-12-03 |
| <a href="#clore-ai">Clore.ai</a> | D | 7 of 20 | 3 | <span class="ratings-con" title="Neither the terms nor the privacy policy name a legal entity, and the terms leave the governing jurisdiction to a later version.">Neither the terms nor the privacy policy name a legal entity, and the terms leave the governing jurisdiction to a later version.</span> | 2026-12-03 |
| <a href="#helium">Helium</a> | D | 7 of 20 | 4 | <span class="ratings-con" title="HIP 149 retired Proof-of-Coverage rewards on 6 July 2026; IoT hotspots now earn only for data they carry, and more than 114,000 of them carried none.">HIP 149 retired Proof-of-Coverage rewards on 6 July 2026; IoT hotspots now earn only for data they carry, and more than 114,000 of them carried none.</span> | 2026-12-03 |
| <a href="#idlepay">IdlePay</a> | D | 7 of 20 | 3 | <span class="ratings-con" title="IdlePay pays only in USDT. The typical TRC-20 fee takes 30% of the $10 minimum withdrawal.">IdlePay pays only in USDT. The typical TRC-20 fee takes 30% of the $10 minimum withdrawal.</span> | 2026-12-03 |
| <a href="#nodle">Nodle</a> | D | 7 of 20 | 3 | <span class="ratings-con" title="One reviewer reports very little earned over three to four years; others report daily earnings falling sharply.">One reviewer reports very little earned over three to four years; others report daily earnings falling sharply.</span> | 2026-12-03 |
| <a href="#proxylite">ProxyLite</a> | D | 7 of 20 | 4 | <span class="ratings-con" title="ProxyLite’s app agreement lets it keep dashboard funds if it ends the agreement over a violation of the agreement or Russian law.">ProxyLite’s app agreement lets it keep dashboard funds if it ends the agreement over a violation of the agreement or Russian law.</span> | 2026-12-03 |
| <a href="#titan">Titan Network</a> | D | 7 of 20 | 3 | <span class="ratings-con" title="Titan&#x27;s Galileo testnet paid node rewards in TNT4. An online node earned nothing without an assigned task.">Titan's Galileo testnet paid node rewards in TNT4. An online node earned nothing without an assigned task.</span> | 2026-12-03 |
| <a href="#antgain">AntGain</a> | F | 6 of 20 | 4 | <span class="ratings-con" title="AntGain names no company, address or jurisdiction in its terms, privacy policy, About or Contact pages. The only contacts are a support form and an email address.">AntGain names no company, address or jurisdiction in its terms, privacy policy, About or Contact pages. The only contacts are a support form and an email address.</span> | 2026-12-09 |
| <a href="#unmineable">unMineable (CPU mining, paid in your coin)</a> | F | 6 of 20 | 4 | <span class="ratings-con" title="Unclaimed rewards can be forfeited after six months without a mining or referral reward.">Unclaimed rewards can be forfeited after six months without a mining or referral reward.</span> | 2026-12-03 |
| <a href="#wipter">Wipter</a> | F | 6 of 20 | 3 | <span class="ratings-con" title="Wipter requires a $20 minimum and pays only in USDT on BNB Smart Chain.">Wipter requires a $20 minimum and pays only in USDT on BNB Smart Chain.</span> | 2026-12-03 |
| <a href="#2miners-etc">2Miners ETC</a> | F | 5 of 20 | 5 | <span class="ratings-con" title="The pool charges a 1% fee and holds payouts until your threshold is reached.">The pool charges a 1% fee and holds payouts until your threshold is reached.</span> | 2026-12-03 |
| <a href="#dawn">Dawn Internet</a> | F | 5 of 20 | 3 | <span class="ratings-con" title="Dawn&#x27;s terms give validator points no guaranteed path to redemption or a token distribution.">Dawn's terms give validator points no guaranteed path to redemption or a token distribution.</span> | 2026-12-03 |
| <a href="#deeper-network">Deeper Network</a> | F | 5 of 20 | 5 | <span class="ratings-con" title="Mining rewards are in DPR and depend on a credit score that grows slowly or by staking DPR.">Mining rewards are in DPR and depend on a credit score that grows slowly or by staking DPR.</span> | 2026-12-03 |
| <a href="#passiveapp">PassiveApp</a> | F | 5 of 20 | 3 | <span class="ratings-con" title="The terms allow Passive App to cancel accrued earnings over inaccurate, outdated or incomplete account information.">The terms allow Passive App to cancel accrued earnings over inaccurate, outdated or incomplete account information.</span> | 2026-12-03 |
| <a href="#supportxmr">SupportXMR</a> | F | 5 of 20 | 6 | <span class="ratings-con" title="Paid in Monero only, with a 0.6% pool fee and a 0.1 XMR default threshold before an automatic payout.">Paid in Monero only, with a 0.6% pool fee and a 0.1 XMR default threshold before an automatic payout.</span> | 2026-12-03 |
| <a href="#teneo">Teneo Protocol</a> | F | 5 of 20 | 3 | <span class="ratings-con" title="The Beacon&#x27;s Fragments pay USDC only as prizes in seasonal draws, so running it does not earn a set amount.">The Beacon's Fragments pay USDC only as prizes in seasonal draws, so running it does not earn a set amount.</span> | 2026-12-03 |
| <a href="#uprock">Uprock</a> | F | 5 of 20 | 5 | <span class="ratings-con" title="UpRock bars servers and virtual machines from earning the app’s residential base rate.">UpRock bars servers and virtual machines from earning the app’s residential base rate.</span> | 2026-12-03 |
| <a href="#blockcast">Blockcast (BEACON)</a> | F | 4 of 20 | 5 | <span class="ratings-con" title="The BEACON documentation lists rewards as coming soon and gives no cash-out method or schedule.">The BEACON documentation lists rewards as coming soon and gives no cash-out method or schedule.</span> | 2026-12-03 |
| <a href="#bytebenefit">Bytebenefit</a> | F | 4 of 20 | 7 | <span class="ratings-con" title="The Android app left Google Play in April 2026 after 17 months.">The Android app left Google Play in April 2026 after 17 months.</span> | 2026-12-03 |
| <a href="#ionet">io.net</a> | F | 4 of 20 | 5 | <span class="ratings-con" title="Supplier rewards were paid from token emissions regardless of paid jobs, and GPU owners report sitting idle most of the time.">Supplier rewards were paid from token emissions regardless of paid jobs, and GPU owners report sitting idle most of the time.</span> | 2026-12-03 |
| <a href="#spide">Spide</a> | F | 4 of 20 | 3 | <span class="ratings-con" title="Spide can cancel accrued earnings if it believes account details are inaccurate or incomplete.">Spide can cancel accrued earnings if it believes account details are inaccurate or incomplete.</span> | 2026-12-03 |

</div>

## Provider details

<a id="kryptex-xmr"></a>

### Kryptex Pool (Monero)

**Grade B**, 15 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Monero)](guides/kryptex-xmr.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex charges a 1% PPS+ pool fee and withdrawal fees vary by method. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub runs its own pinned XMRig image against Kryptex Pool's published endpoint. |
| Traffic transparency | Good | Kryptex documents the pool endpoint where XMRig submits Monero shares. |
| Privacy | Good | The pool docs list XMRig and its connection settings. Kryptex also publishes a separate website privacy policy. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Fair | Hashrate and electricity prices vary by hardware and location. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-30.
- Kryptex Pool charges a 1% PPS+ fee on top of XMRig's 1% miner dev fee, and withdrawal fees vary by method. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-11-30.
- The extra electricity used by CPU mining can cost more than the XMR earned. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/kryptex-xmr.md), checked 2026-11-30.

**Pros**

- XMRig is open source and CashPilotClub runs a pinned, signed upstream release. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-30.
- The miner sends hashes to Kryptex Pool's published endpoint and does not relay anyone else's traffic. [Source](https://pool.kryptex.com/en/articles/how-to-mine-monero-en), checked 2026-11-30.
- XMRig is open source, so anyone can review the miner CashPilotClub runs. [Source](https://github.com/xmrig/xmrig), checked 2026-12-03.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="earnapp"></a>

### EarnApp

**Grade C**, 13 of 20 points, 0 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [EarnApp](guides/earnapp.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Both PayPal auto-redeems arrived in about two days or less. |
| Payout terms | Good | $10 minimum for PayPal and Wise, with auto-redeem |
| Account safety | Fair | We found no repeated pattern of accounts banned at cash-out with the balance kept. Trustpilot withholds EarnApp's rating for a breach of its guidelines and says it removed fake reviews, so we did not count its reviews either way. |
| Fit with how CashPilotClub runs it | Poor | Help centre strictly prohibits Docker, VMs and home servers |
| Traffic transparency | Good | Bright Data names its buyers and describes verification and use restrictions. The terms also disclose managed compute work. |
| Privacy | Fair | Closed-source client. Bright Data describes broad collection in EarnApp’s privacy policy. |
| Identity checks | Fair | PayPal may ask for identity and address documents if it limits the account. |
| Support | Fair | Our October ticket took eight days to get a first answer. |
| Earnings realism | Fair | Earnings vary by local demand and can be zero on some days. |
| Longevity | Good | Owned by Bright Data, payments from Bright Data Ltd. |

**Cons**

- EarnApp's help centre says installing it in Docker containers, virtual machines, hosting services or home servers is strictly prohibited, which is how CashPilotClub runs it. [Source](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers), checked 2026-11-04.
- The same help article says an account found running that way is terminated without notice and its pending payments are cancelled. [Source](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers), checked 2026-11-04.
- EarnApp’s privacy policy covers device usage, billing information and possible identity documents. [Source](https://earnapp.com/privacy), checked 2026-12-03.
- PayPal may ask for proof of identity and address if it limits the account. [Source](https://help.earnapp.com/hc/en-us/articles/14472767354897-Where-is-my-PayPal-payment), checked 2026-12-03.
- EarnApp took eight days to answer our October support ticket. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- Earnings depend on demand in your country, and some days may earn nothing. [Source](https://help.earnapp.com/hc/en-us/articles/10197693461137-EarnApp-is-installed-why-am-I-not-earning-money), checked 2026-12-03.
- EarnApp publishes a low monthly ceiling that varies by country and requires demand for your connection. [Source](https://help.earnapp.com/hc/en-us/articles/38640314568721--Comprehensive-EarnApp-Earnings-Guide), checked 2026-12-03.

**Pros**

- A $10 minimum for PayPal and Wise, with auto-redeem that pays out by itself. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnapp.yml), checked 2026-11-04.
- EarnApp belongs to Bright Data, and its PayPal payments arrive from Bright Data Ltd., a named company. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnapp.yml), checked 2026-11-04.
- Both of our PayPal auto-redeems arrived in about two days or less. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- EarnApp names banks, universities and e-commerce platforms among buyers accessing public web data. [Source](https://help.earnapp.com/hc/en-us/articles/10088360315153-What-is-EarnApp-used-for-And-how-does-EarnApp-make-revenue-to-pay-me), checked 2026-12-03.
- Bright Data checks buyers by video, reviews intended use and names prohibited uses. [Source](https://brightdata.com/trustcenter/kyc), checked 2026-12-03.
- The terms explain that devices can also support managed compute work, including AI inference. [Source](https://earnapp.com/user-agreement), checked 2026-12-03.

<a id="kryptex-etc"></a>

### Kryptex Pool (Ethereum Classic)

**Grade C**, 13 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-09. Setup guide: [Kryptex Pool (Ethereum Classic)](guides/kryptex-etc.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex's ETC payout address sent 1.13015325 ETC to a pool miner on 2026-12-07 (https://etc.blockscout.com/tx/0x089be5d4a772bdab67d6b1e3e0035c54aae7dd3baf890d23654c5d24e8a11e7d), and that miner's pool page lists confirmed payouts every four hours up to 2026-12-09. That shows wallet payouts in ETC only. We found no verifiable report of a Bitcoin withdrawal from account mining of ETC, the mode CashPilotClub runs, and no payout of our own. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. Kryptex keeps 1% of rewards as its pool fee, and the miner keeps 0.65% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Fair | The Kryptex terms say nothing about virtual machines, servers or containers. CashPilotClub runs the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Ethereum Classic shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Fair | Kryptex does not oversell GPU mining of ETC; its own ETC guide calls it useless. At the network's high difficulty, earnings before electricity are small for most cards. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. Its terms identify the operator only by its website domain. |

**Cons**

- Kryptex says mining Ethereum Classic on graphics cards is useless because of the network's high difficulty. [Source](https://pool.kryptex.com/en/articles/how-to-mine-etc-en), checked 2026-12-09.
- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-09.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-12-09.
- Kryptex keeps 1% of Ethereum Classic rewards as its pool fee. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-09.
- SRBMiner-Multi keeps 0.65% of hashing time on Ethereum Classic as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-12-09.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Ethereum Classic shares to Kryptex Pool. Checked 2026-12-09.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-09.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-09.

<a id="kryptex-pearl"></a>

### Kryptex Pool (Pearl)

**Grade C**, 13 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Pearl)](guides/kryptex-pearl.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Good | The KRig release license permits downloads and use by mining software. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where KRig submits Pearl shares. |
| Privacy | Fair | Kryptex lists KRig among the tools for mining this coin. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Pearl mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-25.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-25.
- KRig publishes release binaries without source code in its release repository. [Source](https://github.com/kryptex/krig-miner/blob/v1.8.2/LICENSE), checked 2026-12-03.
- Kryptex's website privacy policy covers browsing activity, device identifiers and diagnostics. [Source](https://www.kryptex.com/privacy_policy), checked 2026-12-03.

**Pros**

- KRig's license permits downloading the release and running it from mining software. [Source](https://github.com/kryptex/krig-miner/blob/v1.8.2/LICENSE), checked 2026-11-25.
- KRig uses a published TLS endpoint to submit Pearl shares to Kryptex Pool. [Source](https://github.com/kryptex/krig-miner/blob/master/README.md#usage), checked 2026-11-25.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="kryptex-quantus"></a>

### Kryptex Pool (Quantus)

**Grade C**, 13 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Quantus)](guides/kryptex-quantus.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Good | The KRig release license permits downloads and use by mining software. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where KRig submits Quantus shares. |
| Privacy | Fair | Kryptex lists KRig among the tools for mining this coin. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Quantus mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-28.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-28.
- Kryptex keeps 3% of Quantus rewards as its pool fee. Checked 2026-11-28.
- KRig publishes release binaries without source code in its release repository. [Source](https://github.com/kryptex/krig-miner/blob/v1.8.2/LICENSE), checked 2026-12-03.
- Kryptex's website privacy policy covers browsing activity, device identifiers and diagnostics. [Source](https://www.kryptex.com/privacy_policy), checked 2026-12-03.

**Pros**

- KRig's license permits downloading the release and running it from mining software. [Source](https://github.com/kryptex/krig-miner/blob/v1.8.2/LICENSE), checked 2026-11-28.
- KRig uses a published TLS endpoint to submit Quantus shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/articles/how-to-mine-quantus-en), checked 2026-12-14.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="swarm-bee"></a>

### Swarm (Bee)

**Grade C**, 13 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Swarm (Bee)](guides/swarm-bee.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Swarm reports network-wide staking payouts. We checked the November report and payout docs but could not verify our own receipt or a pattern in individual payout experiences. |
| Payout terms | Fair | Pays xBZZ on Gnosis Chain; you swap and off-ramp yourself, and the 10 xBZZ stake is non-refundable. |
| Account safety | Fair | Permissionless protocol, but the 10 xBZZ stake is non-refundable and can be frozen/slashed on misbehavior. |
| Fit with how CashPilotClub runs it | Good | Ethereum Swarm publishes official multi-arch Docker images for Bee. |
| Traffic transparency | Fair | Encrypted chunk storage with no IP proxying, though uploaders are permissionless and unvetted. |
| Privacy | Good | Bee is open source under the BSD-3-Clause licence. |
| Identity checks | Good | Permissionless node; no signup, account, or KYC required. |
| Support | Fair | Swarm directs node operators to community support on Discord. |
| Earnings realism | Fair | The November report counts 1,843 winning nodes out of 4,079 active staking nodes. |
| Longevity | Good | Ethereum Swarm has developed Bee in the open since 2020. |

**Cons**

- Requires a non-refundable 10 xBZZ stake plus xDAI gas on Gnosis Chain, and pays in xBZZ only. [Source](https://docs.ethswarm.org/docs/bee/working-with-bee/staking), checked 2026-11-30.
- The 10 xBZZ stake cannot be withdrawn once locked, and protocol violations can freeze or slash rewards. [Source](https://docs.ethswarm.org/docs/bee/working-with-bee/staking), checked 2026-11-30.
- Uploaders on Swarm are permissionless; nodes store encrypted chunks without uploader vetting. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/swarm-bee.yml), checked 2026-11-30.
- Swarm directs Bee node troubleshooting to the community Discord. [Source](https://docs.ethswarm.org/docs/bee/working-with-bee/staking/), checked 2026-12-03.
- Fewer than half of active staking nodes won a reward in November 2026, according to Swarm's report. [Source](https://www.ethswarm.org/blog/2026/swarm-state-of-the-network-november-2026/), checked 2026-12-03.

**Pros**

- Ethereum Swarm publishes official multi-arch Docker images (amd64, arm64, arm/v7) for Bee. [Source](https://hub.docker.com/r/ethersphere/bee), checked 2026-11-30.
- Bee is open source under the BSD-3-Clause licence. [Source](https://github.com/ethersphere/bee), checked 2026-11-30.
- Permissionless node with no signup, account, or identity checks. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/swarm-bee.yml), checked 2026-11-30.
- Developed in the open by the Swarm Foundation since 2020. [Source](https://github.com/ethersphere/bee), checked 2026-11-30.

<a id="kryptex-ergo"></a>

### Kryptex Pool (Ergo)

**Grade C**, 12 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Ergo)](guides/kryptex-ergo.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. The miner keeps 1% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Ergo shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Ergo mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-29.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-29.
- Kryptex keeps 1% of Ergo rewards as its pool fee. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-11-29.
- SRBMiner-Multi keeps 1% of hashing time on Ergo as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Ergo shares to Kryptex Pool. Checked 2026-11-29.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="kryptex-ravencoin"></a>

### Kryptex Pool (Ravencoin)

**Grade C**, 12 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Ravencoin)](guides/kryptex-ravencoin.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. The miner keeps 0.85% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Ravencoin shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Ravencoin mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-29.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-29.
- Kryptex keeps 1% of Ravencoin rewards as its pool fee. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-11-29.
- SRBMiner-Multi keeps 0.85% of hashing time on Ravencoin as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Ravencoin shares to Kryptex Pool. Checked 2026-11-29.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="kryptex-xelis"></a>

### Kryptex Pool (Xelis)

**Grade C**, 12 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Xelis)](guides/kryptex-xelis.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. The miner keeps 1.5% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Xelis shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex’s hardware estimates. They model electricity costs, but we found no measured returns to compare with them. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-29.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-29.
- Kryptex keeps 1% of Xelis rewards as its pool fee. Checked 2026-11-29.
- SRBMiner-Multi keeps 1.5% of hashing time on Xelis as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Xelis shares to Kryptex Pool. Checked 2026-11-29.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="mysterium"></a>

### MystNodes

**Grade C**, 12 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [MystNodes](guides/mysterium.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | One of our nodes completed eight automatic settlements between September and November 2026. |
| Payout terms | Fair | About 21% of each settlement goes in fees, paid in MYST |
| Account safety | Unknown | The node terms let MystNodes end an account. We found no rule on what happens to unsettled traffic earnings. |
| Fit with how CashPilotClub runs it | Good | Own Docker image, mysteriumnetwork/myst |
| Traffic transparency | Fair | Operators can limit traffic to vetted business partners. Public traffic is open to anyone if enabled. |
| Privacy | Good | Open-source node software (GPL-3.0) |
| Identity checks | Good | Paid to your own wallet, no phone or ID needed |
| Support | Unknown | Trustpilot has 16 reviews and none in the last year; not enough to judge. |
| Earnings realism | Unknown | The help center describes regional demand and traffic settings. We found no typical home-node earnings figure to check. |
| Longevity | Good | Developed by Blockdev AG in Zug, node project running since 2017 |

**Cons**

- About 21% of every settlement goes in fees, the 20% Hermes fee plus a transaction fee, and earnings are paid in the MYST token. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/mysterium.yml), checked 2026-11-04.
- Public traffic is open to anyone if an operator enables it. [Source](https://help.mystnodes.com/en/articles/8005105-can-my-node-be-used-for-illegal-activities-how-do-we-protect-node-runners), checked 2026-12-03.

**Pros**

- The node software is open source under the GPL-3.0. [Source](https://github.com/mysteriumnetwork/node), checked 2026-11-04.
- Mysterium publishes its own Docker image, mysteriumnetwork/myst. [Source](https://hub.docker.com/r/mysteriumnetwork/myst), checked 2026-11-04.
- Settlement goes to a wallet you own; no phone number or ID is needed. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/mysterium.yml), checked 2026-11-04.
- The node project has run since 2017. [Source](https://github.com/mysteriumnetwork/node), checked 2026-11-04.
- Mysterium's site says the network is developed by Blockdev AG, Zug, Switzerland. [Source](https://www.mysterium.network/), checked 2026-11-06.
- One of our nodes completed eight automatic settlements from September through November 2026, with no failures. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.

<a id="packetstream"></a>

### PacketStream

**Grade C**, 12 of 20 points, 0 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [PacketStream](guides/packetstream.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Fair | We received our PayPal payout the same day. Several other users reported delayed or missing payouts. |
| Payout terms | Fair | PayPal only, 3% cashout fee |
| Account safety | Fair | Earnings tied to fraud can be withheld or reversed |
| Fit with how CashPilotClub runs it | Good | Own Docker image, packetstream/psclient |
| Traffic transparency | Fair | Proxy customers route traffic, no vetting described |
| Privacy | Fair | The Packeter privacy policy lists operating, device and network data. |
| Identity checks | Good | No identity check, a PayPal address is enough |
| Support | Poor | Our ticket was answered in about five hours. Other users report unanswered messages about withdrawals. |
| Earnings realism | Fair | Earnings depend on traffic routed through the connection. Several users report slow earnings. |
| Longevity | Good | Named company under California law, running since 2018 |

**Cons**

- Trustpilot notes PacketStream has not replied to negative reviews; reviewers report unanswered emails. [Source](https://www.trustpilot.com/review/packetstream.io), checked 2026-11-04.
- Trustpilot reviewers in 2025 and 2026 report payouts arriving late or not at all, and one long-time user says payouts slowed and then stopped; others in 2026 report being paid. [Source](https://www.trustpilot.com/review/packetstream.io), checked 2026-11-04.
- PayPal only, with a 3% cashout fee; users in countries PayPal does not serve have no other method. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms let PacketStream withhold, reverse or invalidate earnings it ties to fraud, manipulation or prohibited activity. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms say proxy customers and PacketStream itself route traffic through your connection; they describe no vetting of ordinary buyers. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The Packeter policy lists device details, approximate location, connection status, traffic volume and diagnostics. [Source](https://packetstream.io/privacy-policy/), checked 2026-12-03.
- Three users report slow earnings. One says it took nearly a year to reach the payout minimum with the app running around the clock. [Source](https://www.trustpilot.com/review/packetstream.io), checked 2026-12-03.

**Pros**

- PacketStream publishes its own Docker image, packetstream/psclient. [Source](https://hub.docker.com/r/packetstream/psclient), checked 2026-11-06.
- The terms only require a device and connection you own or may use. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms describe no identity check; a payout needs a PayPal address. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms name PacketStream Inc. under California law. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- PacketStream has run since 2018. [Source](https://proxyway.com/reviews/packetstream-proxies), checked 2026-11-04.
- Our PayPal payout arrived about 15 hours after we requested it. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- PacketStream answered our support ticket in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.

<a id="sia-hostd"></a>

### Sia (hostd)

**Grade C**, 12 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Sia (hostd)](guides/sia-hostd.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Sia's contract settlement docs and public host accounts. We have no first-hand payout or enough independent reports to establish a record. |
| Payout terms | Fair | Siacoin to your own wallet, you sell on an exchange |
| Account safety | Fair | Collateral burned if the host misses storage proofs |
| Fit with how CashPilotClub runs it | Good | Published as a container image by the Sia Foundation |
| Traffic transparency | Fair | Encrypted fragments, no IP routing, renters not described |
| Privacy | Good | Open-source hostd (MIT) |
| Identity checks | Good | Permissionless, no signup or account |
| Support | Unknown | The Sia Foundation lists email and community support. We did not establish a pattern of ticket responses. |
| Earnings realism | Fair | Only about 30% of offered storage is in use |
| Longevity | Good | Developed in the open by the Sia Foundation since 2022 |

**Cons**

- Earnings are Siacoin in your own wallet: there is no payout to a bank, so you sell on an exchange yourself. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/sia-hostd.yml), checked 2026-11-04.
- Collateral is locked per contract and burned if the host misses storage proofs by going offline or losing data. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/sia-hostd.yml), checked 2026-11-04.
- Only about 30% of the storage offered on the network is in use, so a new host competes for little demand. [Source](https://sia.tech/provide-storage), checked 2026-11-04.
- Renters store encrypted file fragments and nobody routes traffic through your IP, but we did not find where Sia says who the renters are or how they are checked. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/sia-hostd.yml), checked 2026-11-04.

**Pros**

- hostd is developed in the open by the Sia Foundation, since 2022. [Source](https://github.com/SiaFoundation/hostd), checked 2026-11-04.
- hostd is open source under the MIT licence. [Source](https://github.com/SiaFoundation/hostd), checked 2026-11-04.
- The Sia Foundation publishes hostd as a container image. [Source](https://github.com/SiaFoundation/hostd), checked 2026-11-04.
- Permissionless: no signup or account. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/sia-hostd.yml), checked 2026-11-04.

<a id="bytelixir"></a>

### Bytelixir

**Grade C**, 11 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Bytelixir](guides/bytelixir.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Our November USDC payout arrived in about four minutes. |
| Payout terms | Fair | Crypto only, minimum $5 (USDT) to $250 (Bitcoin) |
| Account safety | Fair | The app license lets ByteLixir delete an account and its credits for rule violations. |
| Fit with how CashPilotClub runs it | Poor | CashPilotClub tracks earnings. You set up the ByteLixir app yourself. The FAQ describes server installs. The app license prohibits them. |
| Traffic transparency | Good | ByteLixir lists allowed uses and verifies businesses before access. |
| Privacy | Fair | The closed-source app has a privacy policy that covers usage and verification records. |
| Identity checks | Fair | Every withdrawal requires phone verification. Larger withdrawals also require identity verification. |
| Support | Unknown | Bytelixir replies to negative Trustpilot reviews, typically within a day, but that is not a ticket answer; we have no ticket of our own and found no reports about tickets either way. |
| Earnings realism | Fair | Earnings depend on local demand, and the app can be online with no paid traffic. |
| Longevity | Good | The policy names Singapore-based BTLX. The service dates to 2023. |

**Cons**

- The app license prohibits installation on hosting services, including home servers. [Source](https://bytelixir.com/en/license-agreement), checked 2026-12-03.
- The FAQ describes Windows server installs, which conflicts with the app license. [Source](https://bytelixir.com/en/faq), checked 2026-12-03.
- Crypto only, and the minimum depends on the coin, from $5 for USDT to $250 for Bitcoin. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bytelixir.yml), checked 2026-11-04.
- The app license allows ByteLixir to delete an account and its earned credits if it reasonably believes the rules were breached. [Source](https://bytelixir.com/en/license-agreement), checked 2026-12-03.
- ByteLixir keeps login history and traffic records for two years after account closure. [Source](https://bytelixir.com/en/privacy-policy), checked 2026-12-03.
- ByteLixir verifies a mobile phone number for every withdrawal and requires identity checks for larger withdrawals. [Source](https://bytelixir.com/llms-full.txt), checked 2026-12-03.
- ByteLixir reports modest monthly earnings per device. Local demand can leave an online device earning nothing. [Source](https://bytelixir.com/en/faq), checked 2026-12-03.

**Pros**

- Our November USDC payout arrived in about four minutes. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- ByteLixir lists approved uses such as market research and checks business registration and intended use before granting access. [Source](https://bytelixir.com/en/ethical-use), checked 2026-12-03.
- ByteLixir names BTLX as its operator in Singapore. [Source](https://bytelixir.com/en/privacy-policy), checked 2026-12-03.
- ByteLixir documented its live Android and Windows earning app in April 2023. [Source](https://bytelixir.com/en/blog/sell-internet-bandwidth-with-bytelixir), checked 2026-12-03.

<a id="earnfm"></a>

### Earn.fm

**Grade C**, 11 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Earn.fm](guides/earnfm.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Multiple reviewers report receiving payouts, including in 2026. We found isolated reports of a late or missing payout. |
| Payout terms | Fair | The minimum withdrawal is $15. Earn.fm’s help describes redeeming approved payouts through Tremendous. |
| Account safety | Unknown | We checked Earn.fm’s suspension guide, terms and reviewer reports. We found no rule on what happens to earned funds after a ban or repeated reports of confiscation. |
| Fit with how CashPilotClub runs it | Good | Own Docker image, earnfm/earnfm-client |
| Traffic transparency | Fair | Earn.fm says data scientists use the bandwidth. The help page does not explain how it checks who can buy access. |
| Privacy | Fair | Earn.fm’s iOS privacy disclosure lists contact details and diagnostics. |
| Identity checks | Fair | Billing profile with legal name and address first |
| Support | Fair | Reviewers report email and Discord support not answering |
| Earnings realism | Unknown | Earn.fm’s help says earnings depend on demand in your region. App-store reviews differ, and we found no measured range for a typical home connection. |
| Longevity | Good | TeraShift GmbH has published Earn.fm since 2023. |

**Cons**

- A $15 minimum, a $1 to $3 fee on USDT, and a bank wire only from $1,000. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnfm.yml), checked 2026-11-04.
- Before the first payout you fill in a billing profile with your legal name and address. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnfm.yml), checked 2026-11-04.
- Reviewers in 2025 report support on email and Discord not answering; Trustpilot notes Earn.fm has not replied to negative reviews. [Source](https://www.trustpilot.com/review/earn.fm), checked 2026-11-04.
- Earn.fm requires at least $15 before a withdrawal. PayPal payouts are redeemed through Tremendous. [Source](https://help.earn.fm/portal/en/kb/articles/what-do-i-do-if-i-did-not-receive-my-payout), checked 2026-12-03.
- Earn.fm says data scientists use the bandwidth. It does not explain who qualifies for access. [Source](https://help.earn.fm/portal/en/kb/articles/is-earnfm-secure), checked 2026-12-03.
- Earn.fm’s iOS privacy disclosure says the app may collect contact details and diagnostics. The developer may use contact data for marketing. Checked 2026-12-03.

**Pros**

- Earn.fm publishes its own Docker image, earnfm/earnfm-client. [Source](https://hub.docker.com/r/earnfm/earnfm-client), checked 2026-11-04.
- Several Earn.fm users report receiving their payouts, including two who reported their first withdrawal in 2026. [Source](https://www.trustpilot.com/review/earn.fm), checked 2026-12-03.
- TeraShift GmbH is the listed seller. Earn.fm’s App Store release history goes back to 2023. [Source](https://itunes.apple.com/lookup?id=6459364793&country=us), checked 2026-12-03.

**Notable incidents**

- **2026-11-02 — Google names EarnFM's Fleet SDK in the XCPE TV-box botnet**: Google's threat intelligence team found EarnFM's Fleet SDK loaded on infected Android TV boxes by another proxy SDK, turning them into proxy exit nodes. The report names the box maker Videostrong as the operator; it does not say EarnFM ran the botnet. [Source](https://cloud.google.com/blog/topics/threat-intelligence/shutting-the-door-on-the-xcpe-botnet).

<a id="ocean"></a>

### OCEAN

**Grade C**, 11 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [OCEAN](guides/ocean.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | OCEAN’s published payment rules and public block data do not establish whether miners routinely get paid on time. |
| Payout terms | Fair | Bitcoin only, a 2% fee, and 0.01048576 BTC before an on-chain payout. Lightning payouts are opt-in. |
| Account safety | Fair | The pool uses payout addresses and reserves a right to redistribute rewards tied to a termination reason. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub reads OCEAN balances. You run the miner yourself. |
| Traffic transparency | Good | OCEAN lists prohibited uses in its terms and documents how it accepts and counts work. |
| Privacy | Good | The gateway is open source. The pool describes mining and connection logs in its terms. |
| Identity checks | Good | OCEAN needs only the Bitcoin address it pays. There is no account. |
| Support | Unknown | OCEAN lists a direct contact address. We found no matching reports about ticket responses and did not open a ticket. |
| Earnings realism | Unknown | The pool documents how it weights submitted work. We found no comparison of an earnings projection with an observed payout at the same hashrate. |
| Longevity | Fair | OCEAN has a named operator and succeeded Eligius, which operated from 2011 to 2017. |

**Cons**

- Paid in Bitcoin only, and nothing is paid on-chain until your balance reaches 0.01048576 BTC. [Source](https://ocean.xyz/docs/lightning), checked 2026-11-25.
- A 2% pool fee, or 1% when you build your own block templates with DATUM. [Source](https://ocean.xyz/), checked 2026-11-25.
- OCEAN can withhold expected rewards tied to conduct that led it to terminate a miner’s access. [Source](https://ocean.xyz/docs/terms), checked 2026-12-03.
- Bitcoin Ocean, LLC launched OCEAN in 2023 as the successor to the earlier Eligius pool. [Source](https://www.prnewswire.com/news-releases/ocean-innovates-bitcoin-miners-offered-first-ever-choice-in-block-template-construction--883090941.html), checked 2026-12-03.

**Pros**

- No account and no identity check. OCEAN asks only for the Bitcoin address it pays. [Source](https://ocean.xyz/), checked 2026-11-25.
- OCEAN documents running its DATUM Gateway in Docker. The gateway still needs a Bitcoin node and separate mining hardware. [Source](https://github.com/OCEAN-xyz/datum_gateway/blob/master/doc/INSTALL.md), checked 2026-12-03.
- OCEAN pools miners’ work to find Bitcoin blocks. Its technical documentation explains how valid shares count toward rewards. [Source](https://ocean.xyz/docs/tides), checked 2026-12-03.
- OCEAN publishes its DATUM Gateway source. [Source](https://github.com/OCEAN-xyz/datum_gateway), checked 2026-12-03.
- OCEAN’s terms list the connection and mining records it collects. They say it uses no external analytics provider that independently retains this activity. [Source](https://ocean.xyz/docs/terms), checked 2026-12-03.

<a id="proxybase"></a>

### ProxyBase

**Grade C**, 11 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-04. Setup guide: [ProxyBase](guides/proxybase.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The dashboard marked our October withdrawal complete. We checked for a matching on-chain transfer and independent payout reports. Receipt remains unverified. |
| Payout terms | Fair | Crypto only (USDC, POL, Litecoin), $0.20 minimum |
| Account safety | Fair | The Peer terms allow earnings forfeiture for fraud. |
| Fit with how CashPilotClub runs it | Good | Own peer client image, supports datacentre IPs |
| Traffic transparency | Fair | ProxyBase names business buyers and says it vets them. It gives no screening details. |
| Privacy | Good | The Peer privacy policy lists limited account, network, device and payout data. |
| Identity checks | Good | Only an address typed into the request |
| Support | Unknown | No reports found. |
| Earnings realism | Fair | Regional demand governs how much you share. Datacenter rates are lower. |
| Longevity | Fair | Old backend shut in 2026, old-image containers stopped earning |

**Cons**

- ProxyBase switched peer clients in 2026 and shut the old backend, so containers on the old image kept running and stopped earning. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/proxybase.md), checked 2026-11-04.
- Crypto only, as USDC on Polygon, POL or Litecoin, with no fiat method. The minimum is $0.20 and ProxyBase pays the network fee. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/proxybase.md), checked 2026-11-04.
- ProxyBase Peer can take back earnings it attributes to fraudulent activity. [Source](https://peer.proxybase.org/terms.html), checked 2026-12-03.
- ProxyBase says it vets business buyers but gives no details on how it does so. [Source](https://peer.proxybase.org/privacy.html), checked 2026-12-03.
- ProxyBase pays less for datacenter traffic. Local demand determines how much you can share. Checked 2026-12-03.

**Pros**

- A withdrawal needs only an address typed into the request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase.yml), checked 2026-11-04.
- ProxyBase publishes its own peer client image and supports datacentre IPs. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase.yml), checked 2026-11-04.
- The Peer privacy policy limits device metrics to app version, uptime and total bandwidth shared. [Source](https://peer.proxybase.org/privacy.html), checked 2026-12-03.

<a id="vast-ai"></a>

### Vast.ai

**Grade C**, 11 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Vast.ai](guides/vast-ai.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The payout guide gives the invoicing schedule. We could not verify how regularly funds arrive on time. |
| Payout terms | Good | No fee, Wise, PayPal or Stripe from $20, smaller balances roll forward |
| Account safety | Unknown | The filed hosting agreement allows withholding for breaches and preserves accrued payment obligations after termination. We did not find a matching pattern of cash-out bans. |
| Fit with how CashPilotClub runs it | Good | Install Vast.ai’s host software separately. |
| Traffic transparency | Fair | Vast.ai describes how customers rent GPUs. Its marketplace guide does not explain how it screens renters. |
| Privacy | Fair | Vast.ai’s publicly filed hosting agreement does not give hosts access to the host software source code. |
| Identity checks | Fair | Verification requirements depend on the payout provider and country. |
| Support | Fair | Three hosts on Trustpilot report that support answered a problem with their machine, once after a slow first reply. Two hosts report payout problems that support had not solved. |
| Earnings realism | Fair | Earns only while rented, depends on rental type and reliability |
| Longevity | Good | Vast.ai incorporated in 2016 and launched the marketplace in 2018. |

**Cons**

- A host earns only while rented, and Vast's own figures for a consumer GPU depend on rental type and reliability score. [Source](https://vast.ai/article/how-much-money-can-you-earn-renting-out-your-gpu-on-vast-ai), checked 2026-11-04.
- Vast.ai describes how customers rent GPUs. Its marketplace guide does not explain how it screens renters. [Source](https://docs.vast.ai/guides/concepts), checked 2026-12-03.
- Vast.ai’s marketplace privacy policy lists broad contact, demographic, and payment data collection. [Source](https://vast.ai/privacy), checked 2026-12-03.
- Vast.ai’s publicly filed hosting agreement does not give hosts access to the host software source code. [Source](https://newsfile.futunn.com/public/NN-PersistNoticeAttachment/7781/20241119/SEDAR_PLUS/CSA_SEDAR_PLUS_NOTICE_RECORD_ID_60110.pdf#page=2), checked 2026-12-03.
- Vast.ai requires a verified account with a payout provider that can receive business payments. [Source](https://docs.vast.ai/host/payment), checked 2026-12-03.
- Vast.ai sends hosts to other operators on Discord for machine setup and troubleshooting. [Source](https://docs.vast.ai/host/hosting-overview), checked 2026-12-03.

**Pros**

- Vast says the rate a host sets is the rate it receives, with no fee deducted. Checked 2026-11-04.
- Payouts go by Wise, PayPal or Stripe from a $20 minimum, invoiced weekly; a smaller balance rolls forward to the next week. [Source](https://docs.vast.ai/host/payment), checked 2026-11-06.
- Vast.ai documents hosting from a Linux server. [Source](https://docs.vast.ai/host/hosting-overview), checked 2026-12-03.
- Vast.ai incorporated in 2016 and launched the marketplace in 2018. [Source](https://vast.ai/about), checked 2026-12-03.
- Three Trustpilot reviewers who host on Vast.ai report, in July and August 2026, that support answered them about a problem with a hosted machine. One says the first answer took some back and forth. [Source](https://www.trustpilot.com/review/vast.ai), checked 2026-12-08.

<a id="honeygain"></a>

### Honeygain

**Grade D**, 12 of 20 points, 0 of 10 criteria unchecked, reviewed 2026-12-25. Setup guide: [Honeygain](guides/honeygain.md).

- Capped at D: A poor payout record or poor account safety caps the grade at D, because getting paid is the point.

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Our three PayPal payouts arrived in about a day each. |
| Payout terms | Poor | Unpaid earnings can be written off after 24 months |
| Account safety | Poor | Suspends accounts automatically and removes the credits; reviewers report it at withdrawal |
| Fit with how CashPilotClub runs it | Good | Own Docker image, honeygain/honeygain |
| Traffic transparency | Good | Honeygain names buyer categories and says it screens business clients before giving access. |
| Privacy | Fair | The privacy policy covers device telemetry and app analytics. |
| Identity checks | Fair | Tipalti needs SMS, name, address and date of birth before PayPal |
| Support | Fair | Honeygain's help centre warns of a several-business-day reply time. |
| Earnings realism | Fair | Earnings depend on demand and location, slow to reach $20 |
| Longevity | Good | Run by Honeygain UAB (Lithuania), founded 2019 |

**Cons**

- Three Trustpilot reviewers, on 10 November, 16 December and 21 December 2026, report that Honeygain suspended or blocked their account when they went to withdraw, and that they did not get the money. [Source](https://www.trustpilot.com/review/honeygain.com), checked 2026-12-25.
- The help centre says an automated system suspends accounts, that Honeygain will not say which activity caused it, and that credits earned up to the suspension are removed. [Source](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended), checked 2026-12-25.
- Honeygain blocked our account without warning on 22 December 2026. The first answer to our appeal named no rule we broke and did not promise a human review. Two of our devices had at times shared an IP address, which the rules do not allow. The appeal was still open on 25 December. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-25.
- The terms let Honeygain write off earnings that reached the $20 threshold and were not paid out within 24 months, and treat earnings as expired after six months without use. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- The minimum is $20, and PayPal payouts go through Tipalti, which charges $2.02 per payment. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/honeygain.yml), checked 2026-11-04.
- The terms let Honeygain suspend an account and withhold or write off earnings it considers accumulated under false pretenses. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- Before the first PayPal payout, Tipalti makes you confirm a mobile number by SMS and give your name, address and date of birth. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/honeygain.yml), checked 2026-11-04.
- Honeygain's own replies to low-earnings reviews say earnings depend on network demand and location; reviewers report taking a very long time to reach the $20 minimum. [Source](https://www.trustpilot.com/review/honeygain.com), checked 2026-11-04.
- The privacy policy lists device details, approximate location, when the app was last seen and usage analytics. [Source](https://www.honeygain.com/privacy-policy/), checked 2026-12-03.
- The help centre warns that support replies take four to five business days during high demand. [Source](https://support.honeygain.com/hc/en-us/articles/30688365946908-What-is-Tipalti-and-how-do-I-register), checked 2026-12-03.
- On 12 November 2026 Honeygain told a reviewer with a blocked account that a high volume of support tickets was slowing its replies. [Source](https://www.trustpilot.com/reviews/6af30452c0dcae9e897e466e), checked 2026-12-25.

**Pros**

- Honeygain publishes its own Docker image, honeygain/honeygain. [Source](https://hub.docker.com/r/honeygain/honeygain), checked 2026-11-04.
- The terms name the operator, Honeygain UAB, registered in Vilnius, Lithuania. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- Honeygain's press page says it was founded in 2019. [Source](https://www.honeygain.com/press-area/), checked 2026-11-04.
- All three of our PayPal payouts arrived in about one day through Tipalti, the last one a week before our account was suspended. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-25.
- The help centre says you can appeal a suspension and that each appeal is investigated case by case. [Source](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended), checked 2026-12-25.
- Honeygain says PayPal payouts usually take two to three business days after Tipalti registration. [Source](https://support.honeygain.com/hc/en-us/articles/30688365946908-What-is-Tipalti-and-how-do-I-register), checked 2026-12-03.
- Honeygain's terms name market research, brand protection and web analytics companies as buyers. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-12-03.
- Honeygain says it asks businesses how they will use the traffic before granting access. It requires lawful use. [Source](https://support.honeygain.com/hc/en-us/articles/30688324352668-Is-Honeygain-safe), checked 2026-12-03.

**Notable incidents**

- **2026-11-02 — Google names Honeygain's AppSalt SDK in the XCPE TV-box botnet**: Google's threat intelligence team found Honeygain's AppSalt proxy SDK started on infected Android TV boxes without a consent screen, turning them into proxy exit nodes. The report names the box maker Videostrong as the operator; it does not say Honeygain ran the botnet. [Source](https://cloud.google.com/blog/topics/threat-intelligence/shutting-the-door-on-the-xcpe-botnet).
- **2026-12-22 — Honeygain suspended our own account without warning or explanation**: Honeygain blocked our account with just over $10 in it, and its first answer said suspensions are automatic and a human review is not guaranteed. Its fraud team got the appeal on 25 December, support had no update on 29 December, and on 31 December we sent a formal GDPR request for our data, a human review and the reason. Two of our devices had at times shared an IP address, which the rules do not allow. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md#honeygain-account-suspension).

<a id="flux"></a>

### Flux

**Grade D**, 10 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Flux](guides/flux.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Flux publishes its on-chain reward schedule. We found too few reports to verify whether eligible nodes are consistently paid on time. |
| Payout terms | Fair | Smallest node tier locks 1,000 FLUX as collateral |
| Account safety | Unknown | Flux documents automatic deactivation for nodes below the availability or performance threshold. We did not establish how often it happens. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Flux. Operators set up their own FluxNode. |
| Traffic transparency | Fair | Flux describes what customers deploy. We found no published description of screening customers. |
| Privacy | Good | Open-source daemon (MIT) |
| Identity checks | Good | The FluxNode setup uses a Flux wallet and node credentials. |
| Support | Unknown | No pattern found. |
| Earnings realism | Fair | Block reward drops 10% a year, small tiers weak in dollars |
| Longevity | Fair | The project started as Zel and rebranded to Flux in 2021. |

**Cons**

- The smallest node tier needs 1,000 FLUX locked as collateral. [Source](https://runonflux.com/fluxnodes/), checked 2026-11-04.
- The block reward drops 10% every year, and a 2026 guide found small-tier rewards weak in dollar terms. [Source](https://www.depinrun.com/guides/fluxnode-operator-guide), checked 2026-11-04.
- Flux says developers and businesses deploy applications to FluxNodes. We found no description of how it screens customers. [Source](https://docs.runonflux.com/fluxcloud/introduction/), checked 2026-12-03.
- Zel rebranded to Flux in 2021. [Source](https://shop.runonflux.com/pages/our-story), checked 2026-12-03.

**Pros**

- The Flux daemon is open source under the MIT licence. [Source](https://github.com/RunOnFlux/fluxd), checked 2026-11-04.
- Flux documents running a FluxNode on physical hardware or a virtual server. [Source](https://docs.runonflux.com/fluxnodes/arcaneos-fluxnode/how-to-install-arcane-os/), checked 2026-12-03.
- The documented self-hosted setup uses a wallet and node credentials without a separate identity check. [Source](https://docs.runonflux.com/fluxnodes/arcaneos-fluxnode/step-by-step-guide/configure-your-fluxnode/), checked 2026-12-03.

<a id="kryptex-quai"></a>

### Kryptex Pool (Quai)

**Grade D**, 10 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Quai)](guides/kryptex-quai.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Poor | Quai pays only to a Quai wallet after confirmation. A wallet with no mining activity for 90 days loses unpaid earnings. |
| Account safety | Unknown | Quai uses direct wallet payouts. We checked the inactive-wallet policy and public reviews for how the pool handles restrictions at cash-out. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Quai shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees your Quai address, worker name and IP address. |
| Identity checks | Good | Kryptex Pool accepts a public Quai address with no account. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Quai mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex resets unpaid direct-wallet earnings after 90 days without mining to that wallet. [Source](https://pool.kryptex.com/articles/how-long-pool-keep-coins-en), checked 2026-12-03.
- Kryptex does not convert Quai to Bitcoin yet, so you need a Quai wallet. Checked 2026-11-29.
- Quai blocks take about two weeks to confirm, and Kryptex pays only confirmed coins. [Source](https://pool.kryptex.com/articles/how-pool-works-en), checked 2026-11-29.
- Kryptex keeps 1% of Quai rewards as its pool fee. Checked 2026-11-29.
- SRBMiner-Multi keeps 0.85% of hashing time on Quai as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Quai shares to Kryptex Pool. Checked 2026-11-29.
- You can mine Quai on Kryptex Pool with a public address and no account. [Source](https://pool.kryptex.com/en/articles/quai-kawpow-mining-en), checked 2026-11-29.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="kryptex-tari-cuckaroo29"></a>

### Kryptex Pool (Tari Cuckaroo29)

**Grade D**, 10 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Tari Cuckaroo29)](guides/kryptex-tari-cuckaroo29.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Fair | Kryptex holds auto-converted Bitcoin in an account. Account withdrawal fees and minimums vary. Direct payout starts at 200 XTM. |
| Account safety | Unknown | We checked the account suspension and inactivity terms and found no policy on paying the balance of a banned account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub tracks Tari Cuckaroo29 on Kryptex Pool. You set up its miner separately. |
| Traffic transparency | Fair | Kryptex publishes its Stratum endpoints for Tari Cuckaroo29 shares. |
| Privacy | Fair | Kryptex lists lolMiner among the tools for mining this coin. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Tari Cuckaroo29 mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex lists crypto and Volet for account payouts. Conventional bank or PayPal payouts are absent from its fee schedule. [Source](https://www.kryptex.com/en/fees), checked 2026-12-03.
- Unpaid direct-wallet earnings expire after 90 days without mining to that wallet. [Source](https://pool.kryptex.com/articles/how-long-pool-keep-coins-en), checked 2026-12-03.
- Kryptex identifies its pool as the destination for mining shares. Its setup guide gives no details about buyers or vetting. [Source](https://pool.kryptex.com/en/articles/mining-manual-en), checked 2026-12-03.
- lolMiner publishes release binaries without source code in its release repository. [Source](https://github.com/Lolliedieb/lolMiner-releases), checked 2026-12-03.
- Kryptex's website privacy policy covers browsing activity, device identifiers and diagnostics. [Source](https://www.kryptex.com/privacy_policy), checked 2026-12-03.
- Kryptex’s terms give no guidance on running a miner on a server or in a container. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-03.

**Pros**

- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="kryptex-tari-randomx"></a>

### Kryptex Pool (Tari RandomX)

**Grade D**, 10 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-04. Setup guide: [Kryptex Pool (Tari RandomX)](guides/kryptex-tari-randomx.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Poor | This setup credits auto-converted Bitcoin to a Kryptex account. Account withdrawal fees vary, and funds can be lost if the account is deleted for inactivity. |
| Account safety | Unknown | We checked the account suspension and inactivity terms and found no policy on paying the balance of a banned account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub runs XMRig for Tari RandomX. Kryptex publishes the pool settings for XMRig. |
| Traffic transparency | Fair | Kryptex publishes its Stratum endpoints for Tari RandomX shares. |
| Privacy | Good | The pool docs list XMRig and its connection settings. Kryptex also publishes a separate website privacy policy. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex’s hardware estimates. They model electricity costs, but we found no measured returns to compare with them. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-04.
- Kryptex lists crypto and Volet for account payouts. Conventional bank or PayPal payouts are absent from its fee schedule. [Source](https://www.kryptex.com/en/fees), checked 2026-12-03.
- Kryptex identifies its pool as the destination for mining shares. Its setup guide gives no details about buyers or vetting. [Source](https://pool.kryptex.com/en/articles/mining-manual-en), checked 2026-12-03.
- Kryptex’s terms give no guidance on running a miner on a server or in a container. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-03.

**Pros**

- XMRig is open source, so anyone can review the miner CashPilotClub runs. [Source](https://github.com/xmrig/xmrig), checked 2026-12-03.
- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="salad"></a>

### Salad

**Grade D**, 10 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Salad](guides/salad.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Late-2026 reviews report quick PayPal cash-outs, one failed |
| Payout terms | Fair | PayPal is available through Tremendous in supported countries. |
| Account safety | Fair | Salad blocks redemptions when an account is suspended or terminated. |
| Fit with how CashPilotClub runs it | Poor | Run Salad’s desktop app separately. CashPilotClub can collect its earnings. |
| Traffic transparency | Fair | Salad relays video for streaming platforms. Its bandwidth guide does not explain how it screens those buyers. |
| Privacy | Fair | Salad collects a persistent device identifier, hardware details, workloads, and performance data. |
| Identity checks | Fair | Salad can require a mobile number or text verification before redemption. |
| Support | Unknown | We checked Trustpilot and community reports. Some users describe helpful replies and others dispute how cases were handled, with too little evidence to grade the response record. |
| Earnings realism | Fair | Salad says low-end graphics cards can earn very little. |
| Longevity | Good | Salad Technologies has operated since 2018 and launched its managed compute service in 2022. |

**Cons**

- Salad requires written permission to run its earning app in a virtual machine or emulator. [Source](https://salad.com/terms/chefs/), checked 2026-12-03.
- If an account earns no Reward Points for 12 months in a row, its unredeemed balance may expire. [Source](https://salad.com/terms/chefs/), checked 2026-12-05.
- Salad blocks redemptions when an account is suspended or terminated. [Source](https://salad.com/terms/chefs/), checked 2026-12-03.
- Salad relays video for streaming platforms. Its bandwidth guide does not explain how it screens those buyers. [Source](https://support.salad.com/faq/jobs/what-is-bandwidth-sharing/), checked 2026-12-03.
- Salad collects a persistent device identifier, hardware details, workloads, and performance data. [Source](https://salad.com/privacy/), checked 2026-12-03.
- Salad can require a mobile number or text verification before redemption. [Source](https://salad.com/terms/chefs/), checked 2026-12-03.
- Salad says GPU earnings depend on job demand and bandwidth earnings vary with region. [Source](https://support.salad.com/faq/jobs/how-much-can-i-earn-with-salad/), checked 2026-12-03.
- Salad says low-end graphics cards can earn very little. [Source](https://support.salad.com/faq/about-salad/whats-the-catch/), checked 2026-12-03.

**Pros**

- Several Trustpilot reviewers in October and November 2026 report PayPal cash-outs arriving quickly, some more than once; one reviewer in the same period says repeated cash-out attempts failed. [Source](https://www.trustpilot.com/review/salad.com), checked 2026-11-04.
- Salad Technologies has operated since 2018 and launched its managed compute service in 2022. [Source](https://salad.com/about/), checked 2026-12-03.

<a id="sentinel-dvpn"></a>

### Sentinel dVPN

**Grade D**, 10 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Sentinel dVPN](guides/sentinel-dvpn.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Sentinel documents hourly rewards. We searched for node-operator payout reports and found too few to assess reliability. |
| Payout terms | Fair | Paid in P2P token, 20% of each payment goes to stakers |
| Account safety | Unknown | No signup is required. Nodes can lose future subscription traffic after a failed health check. We found no evidence that Sentinel keeps accrued payouts. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Sentinel. Use the provider’s node software. |
| Traffic transparency | Fair | Subscribers and users of Sentinel-based VPN apps use the node. The earnings guide leaves user screening unexplained. |
| Privacy | Good | Node source code published under its own licence |
| Identity checks | Good | Sentinel’s documented node setup uses a locally generated or imported key for on-chain payments. |
| Support | Fair | Sentinel directs node operators to community groups on Telegram and Discord for help. |
| Earnings realism | Unknown | Sentinel documents market-dependent prices and partly subsidized revenue. We found no representative home-node earnings. |
| Longevity | Fair | Token renamed SENT to DVPN in 2021, then P2P in 2025 |

**Cons**

- Payments are in the P2P token, and 20% of every bandwidth payment goes to stakers rather than the node host. [Source](https://docs.sentinel.co/dvpn-nodes/earnings), checked 2026-11-04.
- The token was renamed from SENT to DVPN in 2021 and from DVPN to P2P in 2025. [Source](https://medium.com/sentinel/sentinel-is-changing-its-ticker-from-dvpn-to-p2p-with-its-ai-data-layer-launch-e5fde9443e6b), checked 2026-11-04.
- Subscribers and users of Sentinel-based VPN apps use the node. The earnings guide leaves user screening unexplained. [Source](https://docs.sentinel.co/dvpn-nodes/earnings), checked 2026-12-03.
- Sentinel directs node operators to community groups on Telegram and Discord for help. [Source](https://docs.sentinel.co/dvpn-nodes/setup), checked 2026-12-03.

**Pros**

- Sentinel publishes its node source code under its own open source licence. [Source](https://github.com/sentinel-official/sentinel-dvpnx), checked 2026-11-04.
- Sentinel publishes an official Docker image for its dVPN node. [Source](https://docs.sentinel.co/dvpn-nodes/setup), checked 2026-12-03.
- Sentinel’s documented node setup uses a locally generated or imported key for on-chain payments. [Source](https://docs.sentinel.co/dvpn-nodes/setup/manual/node-config), checked 2026-12-03.

<a id="trees-app"></a>

### Trees App

**Grade D**, 10 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-09. Setup guide: [Trees App](guides/trees-app.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | We read the Google Play and App Store listings and searched Reddit, Trustpilot, AppBrain and review sites. More than ten Google Play reviewers between July and December 2026 say they cashed out. Three describe a problem with a cash-out (one cancelled, one held in review for over a week, one missing until support fixed it), which is rare next to the reports of payouts. We have no payout of our own. Reddit and Trustpilot did not load. |
| Payout terms | Fair | A $5 minimum and PayPal through Tremendous, but the processing fee is not fixed and the first cash-out waits for a manual review. |
| Account safety | Fair | The terms let Trees App withhold, reverse or forfeit rewards for invalid activity or breaches. We found no pattern of bans at cash-out. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Trees App. There is no Docker image and no Linux client, so you install its own Windows, macOS or Android app. The terms name virtual machines and emulators among banned means to misrepresent a device, and only one device per IP earns. |
| Traffic transparency | Fair | Names the buyer, Proxidize Ltd, and its uses, and says customers are verified, but not how. |
| Privacy | Fair | Closed-source app. It collects device identifiers and the MAC address, and passes your IP to Proxidize. |
| Identity checks | Fair | Sign-in by email code, Google or Apple. The terms reserve identity and tax checks for payouts. |
| Support | Unknown | Trees App answers Google Play reviews, most recently on 7 December 2026. We have no ticket of our own and found no pattern of ticket outcomes. |
| Earnings realism | Fair | The help centre gives $0.10/GB on desktop. The site's llms.txt claims a monthly figure per device that needs 100-300 GB shared a month at that rate. |
| Longevity | Fair | Trees Research Inc., a Delaware corporation. The domain dates from March 2025 and the iOS app from July 2026. |

**Cons**

- Each withdrawal pays a processing fee that is not fixed and depends on the method and region. [Source](https://help.trees.app/en/articles/12470836-withdrawing-your-earnings-fees), checked 2026-12-09.
- The first cash-out is reviewed by hand and takes 1-3 business days. [Source](https://help.trees.app/en/articles/12470776-when-can-i-request-my-cash-out), checked 2026-12-09.
- The terms let Trees App withhold, reverse or forfeit rewards for errors, fraud, invalid activity, manipulation or any breach of its terms. [Source](https://www.trees.app/terms-of-service), checked 2026-12-09.
- The terms ban VPNs, virtual machines, emulators, device farms and automated tools used to misrepresent a device or location. [Source](https://www.trees.app/terms-of-service), checked 2026-12-09.
- The help centre says each device must be on a different network (IP address), so only one device per network works. [Source](https://help.trees.app/en/articles/13214540-can-i-use-multiple-devices), checked 2026-12-09.
- The terms say Trees App uses customer verification and request logging, but not how Proxidize's customers are checked. [Source](https://www.trees.app/terms-of-service), checked 2026-12-09.
- The privacy policy lists device identifiers and the MAC address, sends your IP and a hashed account id to Proxidize Ltd, and says US state laws may treat this as a sale of personal information. [Source](https://www.trees.app/privacy-policy), checked 2026-12-09.
- The terms require any identity or tax information reasonably requested for payouts. [Source](https://www.trees.app/terms-of-service), checked 2026-12-09.
- The privacy policy lists government-ID details and sanctions screening where required. [Source](https://www.trees.app/privacy-policy), checked 2026-12-09.
- The site's llms.txt claims a monthly earnings figure per device that needs 100-300 GB shared a month at the help centre's $0.10/GB. [Source](https://www.trees.app/llms.txt), checked 2026-12-09.
- Several Google Play reviewers say earnings slow down sharply after the first cash-out or near the $5 minimum. Checked 2026-12-09.
- The Trees App domain was registered in March 2025. [Source](https://pubapi.registry.google/rdap/domain/trees.app), checked 2026-12-09.

**Pros**

- Several Google Play reviewers say they cashed out between July and December 2026, for example in reviews of 18 July and 2 November. Checked 2026-12-09.
- Cash-outs can go to PayPal, a bank account or gift cards, depending on the region. [Source](https://help.trees.app/en/articles/12470836-withdrawing-your-earnings-fees), checked 2026-12-11.
- The terms name the buyer, Proxidize Ltd, and its customers' uses, such as market research, price comparison and search-results monitoring. [Source](https://www.trees.app/terms-of-service), checked 2026-12-09.
- The terms name the operator, Trees Research Inc., a Delaware corporation with an address in New York. [Source](https://www.trees.app/terms-of-service), checked 2026-12-09.
- Cash-outs start at $5. [Source](https://help.trees.app/en/articles/12470776-when-can-i-request-my-cash-out), checked 2026-12-11.

<a id="capacloud"></a>

### CapaCloud

**Grade D**, 9 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-31. Setup guide: [CapaCloud](guides/capacloud.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We searched Reddit and the web for independent CapaCloud host payout reports on 2026-12-30 and found none that we could verify. We have no payout of our own. |
| Payout terms | Fair | Weekly bank payouts via Stripe Connect with no minimum, but a 7-day hold after each rental that lasts longer while a security event or dispute is open, 14-day notice for share changes, up to 4 hours per GPU per month of unpaid security test rentals. Hosts choose their bank account country from a fixed list of countries that Stripe supports, and India is not on it yet. |
| Account safety | Fair | Automatic permanent ban without prior human review if anything except the agent reads the decoy disk image, connects to the decoy console or uses a decoy credential. Frozen earnings are forfeited if no appeal is filed within 14 days or the appeal is refused. We found no pattern of unfair host bans. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not deploy CapaCloud. You install CapaCloud's root agent on a dedicated Ubuntu host; Provider Terms section 7 requires the machine to be used only for CapaCloud rentals while listed, so it cannot share a host with a CashPilotClub worker or other earners. |
| Traffic transparency | Good | Names renters as mostly AI users, verifies each one with Stripe Identity, blocks port 25 and private network ranges, and suspends a renter after repeated network abuse until it reviews the evidence. It says that renters' outbound traffic leaves through the host's own connection and shows the host's IP address, with no CapaCloud tunnel. |
| Privacy | Fair | The root agent monitors processes, user names, loaded kernel modules and log-ins and sends security event records to CapaCloud. The privacy policy documents what is collected and states personal data is not sold. |
| Identity checks | Fair | Payouts need Stripe Connect onboarding, where Stripe checks your identity, bank account and tax information. CapaCloud asks renters, not hosts, for a government ID and a selfie. |
| Support | Unknown | Email support and a 5-business-day appeal review window are documented in the terms. We have no ticket of our own and found no independent pattern of host support outcomes. |
| Earnings realism | Fair | Paid only for rented minutes at a published rate card; site examples are labelled as examples rather than promises, but community demand is unverified and up to 4 hours per month per GPU can be unpaid security test rentals. |
| Longevity | Fair | CapaCloud Corp is a named Wyoming corporation. The platform is in beta (Community tier only), and an earlier blockchain payment option was retired. |

**Cons**

- If any software except the agent (such as a backup, antivirus or indexing tool) reads the decoy disk image in the rental directory, the account is banned permanently without prior human review. Frozen earnings are forfeited if no appeal is filed within 14 days or the appeal is refused. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- Hosts must complete Stripe Connect onboarding (identity, bank account and tax information) before receiving payouts. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- While listed, the machine must be used only for CapaCloud rentals, so it cannot share a host with a CashPilotClub worker or other earning software. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- The agent runs with administrator rights, updates itself automatically, monitors processes, user names, loaded kernel modules and log-ins, and sends security event records to CapaCloud. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- Earnings are held for 7 days after each rental, or longer while a dispute is open. Host shares can change with 14 days' notice, and CapaCloud may run up to 4 hours per GPU per calendar month of unpaid security test rentals. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- Renters' outbound internet traffic leaves through your own connection and shows your IP address. It does not go through a CapaCloud tunnel. [Source](https://www.capa.cloud/gamers), checked 2026-12-31.
- Hosts are paid only for rented minutes, community demand is unverified, and up to 4 hours per GPU each month can be unpaid security test rentals. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- The platform is still in beta and offers only the Community tier. [Source](https://www.capa.cloud/legal/terms), checked 2026-12-30.

**Pros**

- Weekly payouts to a bank account through Stripe Connect with no minimum payout for hosts. [Source](https://www.capa.cloud/legal/provider-terms), checked 2026-12-30.
- Terms name the operator, CapaCloud Corp, a Wyoming corporation with a published street address. [Source](https://www.capa.cloud/legal/terms), checked 2026-12-30.
- Renters must pass a one-time Stripe Identity check before their first rental, port 25 is blocked, and repeated network abuse triggers automatic suspension. [Source](https://www.capa.cloud/legal/renter-terms), checked 2026-12-30.

<a id="ebesucher"></a>

### Ebesucher

**Grade D**, 9 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Ebesucher](guides/ebesucher.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Four reviewers describe prompt payouts, including one in June 2026. |
| Payout terms | Poor | PayPal starts at €2. The terms allow eBesucher to freeze funds or reclaim credits after a rule breach. |
| Account safety | Fair | Repeated rule violations can lead to closure and loss of earnings. |
| Fit with how CashPilotClub runs it | Poor | CashPilotClub does not run eBesucher. You set up the Surfbar in a browser. |
| Traffic transparency | Good | The Surfbar shows advertisers’ websites and campaigns are reviewed against content rules. |
| Privacy | Fair | The policy describes collection for both the account and optional Tasks. |
| Identity checks | Fair | eBesucher documents phone checks. Its payout help advises verifying your PayPal account. |
| Support | Unknown | Several reviewers say support helped. We found too little evidence on typical ticket response times. |
| Earnings realism | Unknown | eBesucher offers more paid pages in German-speaking countries and fewer on Linux. We could not verify what most users earn. |
| Longevity | Good | TurboAd GmbH in Germany, running since 2002 |

**Cons**

- The terms let eBesucher freeze earnings or reclaim paid credits if it finds a rule violation. [Source](https://www.ebesucher.com/terms), checked 2026-12-03.
- eBesucher forbids running the Surfbar on a virtual server. It must stay visible on a connected monitor. [Source](https://www.ebesucher.com/terms), checked 2026-12-03.
- eBesucher can suspend an account without notice and keep its earnings for repeated rule violations. [Source](https://www.ebesucher.com/terms), checked 2026-12-03.
- eBesucher collects account information. For optional Tasks it records search terms and visits to the advertiser’s pages. [Source](https://www.ebesucher.com/privacy-statement), checked 2026-12-03.
- eBesucher may check your phone number with a one-time text message. [Source](https://www.ebesucher.com/privacy-statement), checked 2026-12-03.
- eBesucher’s payout help says restricted PayPal accounts reject incoming payments. [Source](https://www.ebesucher.de/faq/warum-ist-meine-auszahlung-noch-nicht-angekommen), checked 2026-12-03.

**Pros**

- eBesucher has run since 2002. [Source](https://www.ebesucher.com/earn-money/beermoney), checked 2026-11-04.
- The imprint names the operator, TurboAd GmbH, registered in Berlin-Charlottenburg (HRB 160730 B). [Source](https://www.ebesucher.com/imprint), checked 2026-11-06.
- Four reviewers report prompt payouts. Two give a time of two days or up to a week. [Source](https://de.trustpilot.com/review/ebesucher.com), checked 2026-12-03.
- PayPal withdrawals start at €2. The payout FAQ lists no fee for PayPal or SEPA. [Source](https://www.ebesucher.com/faq/how-and-when-can-i-get-my-balance-paid-out), checked 2026-12-03.
- The Surfbar shows ads from site owners and other members. eBesucher reviews each campaign before it runs. [Source](https://www.ebesucher.com/advertising/faq/how-do-i-advertise-in-the-surfbar), checked 2026-12-03.
- The Surfbar rules exclude illegal content, malware, and sites that interfere with it. [Source](https://www.ebesucher.com/terms), checked 2026-12-03.

<a id="golem"></a>

### Golem Network

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Golem Network](guides/golem.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Payments are on-chain per task; we have no provider of our own to report. |
| Payout terms | Fair | Golem jobs pay in GLM on Polygon or Ethereum. |
| Account safety | Unknown | There is no account to ban. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Golem. Operators set up their own provider node. |
| Traffic transparency | Fair | Golem explains how customers send workloads to providers. The public network is open to anyone. |
| Privacy | Good | Open-source provider agent, yagna (GPL-3.0) |
| Identity checks | Good | No account, just a payout wallet |
| Support | Unknown | Golem offers community and direct support. We did not verify how consistently it answers provider questions. |
| Earnings realism | Unknown | Golem publishes provider earnings and a guide to setting prices. We did not verify typical earnings for a home node. |
| Longevity | Fair | Golem Factory GmbH operates the network. Golem relaunched it as Yagna in 2021 and migrated its token. |

**Cons**

- Golem pays only in GLM. It documents payments on Polygon and Ethereum. [Source](https://docs.golem.network/docs/golem/payments), checked 2026-12-03.
- Customers submit workloads to a public network that anyone can join. [Source](https://docs.golem.network/docs/providers/understanding-logs), checked 2026-12-03.
- Golem retired its legacy Clay platform and moved to a new mainnet with a new token. [Source](https://blog.golem.network/gnt-migration-announcement-november-19th-2020-4pm-cet/), checked 2026-12-03.

**Pros**

- The provider agent, yagna, is open source under the GPL-3.0. [Source](https://github.com/golemfactory/yagna), checked 2026-11-04.
- No account: you set a payout wallet in the provider setup. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/golem.yml), checked 2026-11-04.
- The network has run for about ten years. [Source](https://ownyourmind.ai/tokenomics/akash-vs-golem/), checked 2026-11-04.
- Golem's privacy policy names the operator, Golem Factory GmbH in Zug, Switzerland. [Source](https://www.golem.network/privacy), checked 2026-11-06.
- Golem recommends Docker for running a provider and publishes its own provider image. [Source](https://docs.golem.network/docs/providers/provider-installation), checked 2026-12-03.

<a id="herominers-kas"></a>

### HeroMiners Kaspa

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [HeroMiners Kaspa](guides/herominers-kas.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool publishes a payout schedule. We found dated reports of delays but too few current, specific Kaspa receipts or failures to establish a pattern. |
| Payout terms | Fair | HeroMiners lists a 0.9% pool fee, an hourly payment interval, and a minimum threshold of 1 KAS. |
| Account safety | Fair | The terms define ways to release pool-hopping and botnet holds. For other abuse, release is at the pool’s discretion. |
| Fit with how CashPilotClub runs it | Fair | You run the miner and CashPilotClub tracks it. The pool documents conditions for using rented GPU fleets. |
| Traffic transparency | Good | HeroMiners describes how its mining pool uses and verifies work. Its terms set rules against pool hopping and botnet mining. |
| Privacy | Good | The published policy identifies mining and browser data and optional alert identifiers. It requires no personal identity information. |
| Identity checks | Good | The pool sends mining rewards directly to the configured payout address. |
| Support | Unknown | HeroMiners documents Discord, Telegram, and a ticket workflow. We found no reliable recent record of how quickly it answers tickets. |
| Earnings realism | Unknown | The pool documents its rewards and estimator. We found no reliable measured comparison at a stated hashrate and power cost. |
| Longevity | Unknown | The project site dates back several years. Its public terms and About page do not name the legal entity operating the pool. |

**Cons**

- The pool charges a 0.9% fee and holds payouts until your threshold is reached. [Source](https://kaspa.herominers.com/api/stats), checked 2026-11-25.
- If HeroMiners suspects abuse, it can hold unpaid rewards. Outside its stated pool-hopping and botnet procedures, the pool decides whether and when to pay. [Source](https://herominers.com/terms/), checked 2026-12-03.
- HeroMiners can hold payouts when large groups of rented miners connect directly. It documents using a mining proxy for those groups. [Source](https://herominers.com/terms/), checked 2026-12-03.

**Pros**

- The pool combines your work with other miners’ to find blocks and checks every submitted share. [Source](https://herominers.com/about/), checked 2026-12-03.
- The policy lists the technical mining data the pool needs. It describes alerts as optional and says it does not sell or rent user data. [Source](https://herominers.com/privacy/), checked 2026-12-03.
- A payout address is enough to mine and receive payments. HeroMiners requires no account or identity check. [Source](https://herominers.com/about/), checked 2026-12-03.

<a id="herominers-prl"></a>

### HeroMiners Pearl

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-30. Setup guide: [HeroMiners Pearl](guides/herominers-prl.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool publishes a payout schedule. CashPilotClub has not yet confirmed a Pearl payout from this pool. |
| Payout terms | Fair | HeroMiners lists a 1% pool fee, an hourly payment interval, and a minimum threshold of 1 PRL. |
| Account safety | Fair | The terms define how to release a botnet hold. For other abuse, release is at the pool’s discretion. |
| Fit with how CashPilotClub runs it | Fair | You run the miner and CashPilotClub tracks it. The pool documents conditions for using rented GPU fleets. |
| Traffic transparency | Good | HeroMiners describes how its mining pool uses and verifies work. Its terms set rules against botnet mining. |
| Privacy | Good | The published policy identifies mining and browser data and optional alert identifiers. It requires no personal identity information. |
| Identity checks | Good | The pool sends mining rewards directly to the configured payout address. |
| Support | Unknown | HeroMiners offers help on Discord and Telegram. We found no reliable recent record of how quickly it answers. |
| Earnings realism | Unknown | The pool documents its rewards and estimator. We found no reliable measured comparison at a stated hashrate and power cost. |
| Longevity | Unknown | The project site dates back several years. Its public terms and About page do not name the legal entity operating the pool. |

**Cons**

- The pool charges a 1% fee and holds payouts until your threshold is reached. [Source](https://pearl.herominers.com/api/stats), checked 2026-12-30.
- If HeroMiners suspects abuse, it can hold unpaid rewards. Outside its stated botnet procedure, the pool decides whether and when to pay. [Source](https://herominers.com/terms/), checked 2026-12-30.
- HeroMiners can hold payouts when large groups of rented miners connect directly. It documents using a mining proxy for those groups. [Source](https://herominers.com/terms/), checked 2026-12-30.

**Pros**

- The pool combines your work with other miners’ to find blocks and checks every submitted share. [Source](https://herominers.com/about/), checked 2026-12-30.
- The policy lists the technical mining data the pool needs. It describes alerts as optional and says it does not sell or rent user data. [Source](https://herominers.com/privacy/), checked 2026-12-30.
- A payout address is enough to mine and receive payments. HeroMiners requires no account or identity check. [Source](https://herominers.com/about/), checked 2026-12-30.

<a id="herominers-quantus"></a>

### HeroMiners Quantus

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-30. Setup guide: [HeroMiners Quantus](guides/herominers-quantus.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool publishes a payout schedule. CashPilotClub has not yet confirmed a Quantus payout from this pool. |
| Payout terms | Fair | HeroMiners lists a 1% pool fee, an hourly payment interval, and a minimum threshold of 0.11 QTC. |
| Account safety | Fair | The terms define ways to release pool-hopping and botnet holds. For other abuse, release is at the pool’s discretion. |
| Fit with how CashPilotClub runs it | Fair | You run the miner and CashPilotClub tracks it. The pool documents conditions for using rented GPU fleets. |
| Traffic transparency | Good | HeroMiners describes how its mining pool uses and verifies work. Its terms set rules against pool hopping and botnet mining. |
| Privacy | Good | The published policy identifies mining and browser data and optional alert identifiers. It requires no personal identity information. |
| Identity checks | Good | The pool sends mining rewards directly to the configured payout address. |
| Support | Unknown | HeroMiners offers help on Discord and Telegram. We found no reliable recent record of how quickly it answers. |
| Earnings realism | Unknown | The pool documents its rewards and estimator. We found no reliable measured comparison at a stated hashrate and power cost. |
| Longevity | Unknown | The project site dates back several years. Its public terms and About page do not name the legal entity operating the pool. |

**Cons**

- The pool charges a 1% fee and holds payouts until your threshold is reached. [Source](https://quantus.herominers.com/api/stats), checked 2026-12-30.
- If HeroMiners suspects abuse, it can hold unpaid rewards. Outside its stated pool-hopping and botnet procedures, the pool decides whether and when to pay. [Source](https://herominers.com/terms/), checked 2026-12-30.
- HeroMiners can hold payouts when large groups of rented miners connect directly. It documents using a mining proxy for those groups. [Source](https://herominers.com/terms/), checked 2026-12-30.

**Pros**

- The pool combines your work with other miners’ to find blocks and checks every submitted share. [Source](https://herominers.com/about/), checked 2026-12-30.
- The policy lists the technical mining data the pool needs. It describes alerts as optional and says it does not sell or rent user data. [Source](https://herominers.com/privacy/), checked 2026-12-30.
- A payout address is enough to mine and receive payments. HeroMiners requires no account or identity check. [Source](https://herominers.com/about/), checked 2026-12-30.

<a id="kryptex-conflux"></a>

### Kryptex Pool (Conflux)

**Grade D**, 9 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-04. Setup guide: [Kryptex Pool (Conflux)](guides/kryptex-conflux.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Poor | This setup credits auto-converted Bitcoin to a Kryptex account. Account withdrawal fees vary, and funds can be lost if the account is deleted for inactivity. |
| Account safety | Unknown | We checked the account suspension and inactivity terms and found no policy on paying the balance of a banned account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub tracks Conflux on Kryptex Pool. You set up its miner separately. |
| Traffic transparency | Fair | Kryptex publishes its Stratum endpoints for Conflux shares. |
| Privacy | Fair | This setup uses lolMiner. The developer publishes binaries, and we found no miner source code in the release repository. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Conflux mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-04.
- Kryptex lists crypto and Volet for account payouts. Conventional bank or PayPal payouts are absent from its fee schedule. [Source](https://www.kryptex.com/en/fees), checked 2026-12-03.
- Kryptex identifies its pool as the destination for mining shares. Its setup guide gives no details about buyers or vetting. [Source](https://pool.kryptex.com/en/articles/mining-manual-en), checked 2026-12-03.
- The developer publishes lolMiner binaries without miner source code in the release repository. [Source](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a), checked 2026-12-04.
- Kryptex's website privacy policy covers browsing activity, device identifiers and diagnostics. [Source](https://www.kryptex.com/privacy_policy), checked 2026-12-03.
- Kryptex’s terms give no guidance on running a miner on a server or in a container. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-03.

**Pros**

- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="kryptex-nexa"></a>

### Kryptex Pool (Nexa)

**Grade D**, 9 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-04. Setup guide: [Kryptex Pool (Nexa)](guides/kryptex-nexa.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Kryptex Pool’s payout guide and public reports. They did not establish a pattern of on-time payouts. |
| Payout terms | Poor | This setup credits auto-converted Bitcoin to a Kryptex account. Account withdrawal fees vary, and funds can be lost if the account is deleted for inactivity. |
| Account safety | Unknown | We checked the account suspension and inactivity terms and found no policy on paying the balance of a banned account. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub tracks Nexa on Kryptex Pool. You set up its miner separately. |
| Traffic transparency | Fair | Kryptex publishes its Stratum endpoints for Nexa shares. |
| Privacy | Fair | This setup uses lolMiner. The developer publishes binaries, and we found no miner source code in the release repository. |
| Identity checks | Good | A direct wallet payout does not require a Kryptex account. Account withdrawals use email confirmation. |
| Support | Good | Kryptex Pool offers direct support. It answered our message the same day. |
| Earnings realism | Unknown | We checked Kryptex's Nexa mining and revenue figures. We did not find measured home earnings to compare with its calculator. |
| Longevity | Good | Kryptex Pool has operated under its current brand since opening direct access in 2022. |

**Cons**

- Kryptex can delete accounts after a year without login or mining. Its terms warn that funds can be lost. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-04.
- Kryptex lists crypto and Volet for account payouts. Conventional bank or PayPal payouts are absent from its fee schedule. [Source](https://www.kryptex.com/en/fees), checked 2026-12-03.
- Kryptex identifies its pool as the destination for mining shares. Its setup guide gives no details about buyers or vetting. [Source](https://pool.kryptex.com/en/articles/mining-manual-en), checked 2026-12-03.
- The developer publishes lolMiner binaries without miner source code in the release repository. [Source](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a), checked 2026-12-04.
- Kryptex's website privacy policy covers browsing activity, device identifiers and diagnostics. [Source](https://www.kryptex.com/privacy_policy), checked 2026-12-03.
- Kryptex’s terms give no guidance on running a miner on a server or in a container. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-12-03.

**Pros**

- Kryptex pays directly to a mining wallet without requiring a Kryptex account. [Source](https://pool.kryptex.com/articles/about-pool-en), checked 2026-12-03.
- Kryptex documents email confirmation for withdrawals from an auto-convert account. [Source](https://pool.kryptex.com/en/articles/account-mining-en), checked 2026-12-03.
- Kryptex Pool answered our support message in about five hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- xBlock Ventures OÜ identifies itself as the company behind the Kryptex mining platform in a U.S. trademark filing. [Source](https://ttabvue.uspto.gov/ttabvue/ttabvue-92083600-CAN-1.pdf#page=3), checked 2026-12-03.
- Kryptex opened its mining pools for direct access in August 2022. [Source](https://www.kryptex.com/en/news/kryptex-pool-en), checked 2026-12-03.

<a id="onocoy"></a>

### onocoy

**Grade D**, 9 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [onocoy](guides/onocoy.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the claim guide and public on-chain reporting. We found no pattern of timely or delayed payouts for individual stations. |
| Payout terms | Fair | Claims are paid in ONO to a Solana wallet. |
| Account safety | Fair | Fraudulent correction streams can cost the operator their unclaimed rewards. |
| Fit with how CashPilotClub runs it | Fair | onocoy specifies how to send data and leaves container use unaddressed. |
| Traffic transparency | Fair | onocoy describes the users of its data in broad categories. |
| Privacy | Good | The client scripts and Dockerfile are public. |
| Identity checks | Unknown | The reward guide requires a wallet and a validated station. We did not find a payout identity-check policy. |
| Support | Unknown | The documentation lists a support contact. We found no evidence of response times. |
| Earnings realism | Fair | Uptime, signal quality, and station density affect rewards. |
| Longevity | Good | The Swiss association dates to 2021. |

**Cons**

- Station rewards are claimed as ONO through a connected Solana wallet. [Source](https://docs.onocoy.com/documentation/3.-become-a-miner/4.-receive-rewards), checked 2026-11-30.
- onocoy says it bans accounts and forfeits unclaimed rewards for fraudulent correction streams. [Source](https://docs.onocoy.com/documentation/8.-faq-troubleshooting), checked 2026-11-30.
- onocoy lists construction, precision agriculture, and surveying as uses for its correction data. Its service announcement does not explain buyer vetting. [Source](https://onocoy.com/blog/introducing-onocoy-rtk-service-the-future-of-precision-positioning), checked 2026-11-30.
- Base rewards depend on signal quality, uptime, and the density of nearby stations. [Source](https://docs.onocoy.com/documentation/mining-rewards-breakdown), checked 2026-11-30.
- The provider requires streams to meet its technical specifications. Its data-provision terms do not discuss containers. [Source](https://onocoy.com/terms-of-data-provisioning), checked 2026-11-30.

**Pros**

- The RTKLIB wrapper used by CashPilotClub publishes its Dockerfile and scripts for forwarding receiver data. [Source](https://github.com/simeononsecurity/docker-rtklib-onocoy-rtkdirect), checked 2026-11-30.
- The onocoy Association was founded in Switzerland in 2021. [Source](https://onocoy.com/team), checked 2026-11-30.

<a id="srbminer-multi"></a>

### SRBMiner-Multi (GPU mining)

**Grade D**, 9 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [SRBMiner-Multi (GPU mining)](guides/srbminer-multi.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the miner's documentation and the HeroMiners Pearl pool guide. We have no verified payout for this setup. |
| Payout terms | Fair | The pool sets its payout threshold and fee. The miner keeps a share of hashing time. |
| Account safety | Unknown | We checked the miner's licence and the Pearl pool guide. The pool handles payments and we did not verify a pattern of balance forfeiture. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub runs the upstream miner release in its own container. The miner licence leaves container use unaddressed. |
| Traffic transparency | Good | The miner submits work to the pool over an outbound connection. |
| Privacy | Fair | The miner is closed source. The pool sees your payout address, worker name and IP address. |
| Identity checks | Good | HeroMiners lets a miner connect with a public Pearl address. |
| Support | Fair | The developer directs users to its Discord and BitcoinTalk thread. |
| Earnings realism | Fair | Pearl is a new coin. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | The upstream project has a public release history, but we could not verify a legal entity behind it. |

**Cons**

- The miner keeps 2% of hashing time on Pearl and 0.85% on Zano and Ravencoin. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-26.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-26.
- The GPU's electricity can cost more than the coins earned, and Pearl's price moves fast. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/srbminer-multi.md), checked 2026-11-26.
- The developer lists Discord and BitcoinTalk as its support channels. [Source](https://raw.githubusercontent.com/doktor83/SRBMiner-Multi/3.9.0/README.md), checked 2026-12-03.
- The licence does not address containers. It limits mining to systems you are authorized to use. [Source](https://raw.githubusercontent.com/doktor83/SRBMiner-Multi/3.9.0/README.md), checked 2026-12-03.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-26.
- You can mine Pearl on HeroMiners with a public address and no account. [Source](https://pearl.herominers.com/how-to-mine-pearl-prl/), checked 2026-11-26.

<a id="traffmonetizer"></a>

### Traffmonetizer

**Grade D**, 9 of 20 points, 1 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Traffmonetizer](guides/traffmonetizer.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Poor | We received our USDT payout. Users have reported withdrawals that did not arrive. |
| Payout terms | Fair | Crypto, or bank wire from $1,000, PayPal gone |
| Account safety | Fair | The terms permit suspension and forfeit of accrued earnings. |
| Fit with how CashPilotClub runs it | Fair | Terms allow only a residential IP and forbid servers, VPNs and proxies |
| Traffic transparency | Good | TraffMonetizer names marketing and advertising buyers and says it checks buyers and destinations before allowing traffic. |
| Privacy | Fair | The privacy policy lists device data and analytics and says customers may receive location and network information. |
| Identity checks | Good | Only a crypto address confirmed by email |
| Support | Poor | Live chat and email not answering, sometimes for weeks |
| Earnings realism | Fair | Four reviewers from 2023 to 2025 report very slow earnings |
| Longevity | Unknown | The official site names Bytemarket OÜ. Estonia's business register dates it to November 2021. We could not establish an uninterrupted operating history. |

**Cons**

- Trustpilot rates it 1.9; reviewers from 2023 to November 2026 report payouts pending for weeks, or marked completed with no matching transaction. [Source](https://www.trustpilot.com/review/traffmonetizer.com), checked 2026-11-04.
- The same reviewers report live chat and email support not answering, sometimes for weeks. [Source](https://www.trustpilot.com/review/traffmonetizer.com), checked 2026-11-04.
- Crypto or a bank wire from $1,000 only; PayPal is gone, and a request pays whole dollars only. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/traffmonetizer.yml), checked 2026-11-04.
- Four Trustpilot reviewers from 2023 to 2025 report very slow earnings, one of them across four devices. [Source](https://www.trustpilot.com/review/traffmonetizer.com), checked 2026-11-04.
- The terms let Traffmonetizer suspend accounts and cancel accrued earnings if it suspects the account information is inaccurate. [Source](https://traffmonetizer.io/terms-of-service/), checked 2026-12-03.
- The privacy policy lists device model, charging state, location and app analytics. [Source](https://traffmonetizer.io/privacy-policy/), checked 2026-12-03.
- Traffmonetizer's terms allow only a residential IP and forbid servers, VPNs and proxies, so a machine on a hosting connection breaks them. [Source](https://traffmonetizer.io/terms-of-service), checked 2026-11-29.

**Pros**

- A payout needs only a saved crypto address confirmed by email; the dashboard may ask for a messenger contact. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/traffmonetizer.yml), checked 2026-11-04.
- Traffmonetizer publishes its own Docker image, traffmonetizer/cli_v2. [Source](https://hub.docker.com/r/traffmonetizer/cli_v2), checked 2026-11-04.
- Our USDT payout arrived on Arbitrum about two and a half days after we requested it. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/research/our-payouts.md), checked 2026-12-03.
- TraffMonetizer says it verifies marketing and advertising customers before granting access. Its compliance team approves destinations before routing traffic. Checked 2026-12-03.

**Notable incidents**

- **2026-11-02 — Google names the Traffmonetizer SDK in the XCPE TV-box botnet**: Google's threat intelligence team found the Traffmonetizer SDK started on infected Android TV boxes, turning them into proxy exit nodes. The report names the box maker Videostrong as the operator; it does not say Traffmonetizer ran the botnet. [Source](https://cloud.google.com/blog/topics/threat-intelligence/shutting-the-door-on-the-xcpe-botnet).

<a id="urnetwork"></a>

### URnetwork

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [URnetwork](guides/urnetwork.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the current Bittensor settlement documentation and public payout discussions. The reports we found describe the old USDC system, and we found no repeated payout reports for settlement v2. |
| Payout terms | Fair | Provider rewards are crypto only. Settlement v2 credit does not expire, and URnetwork can pay the claim fee. |
| Account safety | Unknown | We checked URnetwork’s account terms and payout documentation. We found no rule or repeated reports on how a ban affects provider rewards. |
| Fit with how CashPilotClub runs it | Good | Own Docker image, works on VPS and residential connections |
| Traffic transparency | Fair | The network carries traffic for members and documents exit filtering. We did not find how it vets users before they join. |
| Privacy | Good | Provider client source code is published |
| Identity checks | Good | A claim needs only a Bittensor wallet you control |
| Support | Unknown | URnetwork replied to our payout-page question. We checked its help documentation and public discussions but found too few other reports to judge its response record. |
| Earnings realism | Unknown | SN25α has a quoted market price. We checked the settlement documentation and subnet market data but found no typical earnings for one home connection. |
| Longevity | Fair | Formerly BringYour, the whitepaper carries the old name |

**Cons**

- URnetwork was formerly BringYour; its archived whitepaper carries the old name. [Source](https://docs.ur.io/archive/whitepaper), checked 2026-11-04.
- URnetwork settles current provider rewards in a Bittensor token. Receiving it requires a Bittensor wallet. [Source](https://ur.io/docs/integrate-provider), checked 2026-12-03.
- URnetwork identifies who can use the connection and describes traffic filters. It does not describe vetting users before granting access. [Source](https://ur.io/docs/overview), checked 2026-12-03.

**Pros**

- URnetwork publishes the source code of its provider client. [Source](https://github.com/urnetwork/connect), checked 2026-11-04.
- URnetwork publishes its own Docker image, bringyour/community-provider, and works on VPS and residential connections. [Source](https://hub.docker.com/r/bringyour/community-provider), checked 2026-11-04.
- A claim needs only a Bittensor wallet you control. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/urnetwork.yml), checked 2026-11-04.
- Settlement v2 credits do not expire. URnetwork pays the network fee when it claims on your behalf. [Source](https://ur.io/docs/api/other), checked 2026-12-03.
- URnetwork pays the network fee when it claims settlement v2 rewards on your behalf. [Source](https://ur.io/docs/api/other), checked 2026-12-03.

<a id="xmrig"></a>

### XMRig (Monero CPU mining)

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [XMRig (Monero CPU mining)](guides/xmrig.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the miner's documentation and pool configuration. The selected pool handles payouts, and we have no confirmed payout for this setup. |
| Payout terms | Fair | The pool sets its payout threshold and any payout fee. |
| Account safety | Unknown | We checked XMRig's pool documentation. Enforcement and forfeiture depend on the pool you choose. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | The miner submits shares to pools over outbound connections. |
| Privacy | Good | The source is public. The pool sees your payout address, worker name and IP address. |
| Identity checks | Good | MoneroOcean and SupportXMR let workers connect with a public Monero address. |
| Support | Unknown | XMRig lists direct and community contact channels. We checked the upstream issue tracker but did not establish a consistent response pattern. |
| Earnings realism | Fair | Hashrate and electricity prices vary by hardware and location. |
| Longevity | Unknown | We checked XMRig's public release history and developer listing. We could not verify a legal entity behind the project. |

**Cons**

- A payout requires enough XMR to meet your pool threshold. [Source](https://api.moneroocean.stream/config), checked 2026-11-25.
- The extra electricity can cost more than the XMR earned. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/xmrig.md), checked 2026-11-25.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-25.

**Pros**

- The miner sends hashes to pools and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-25.
- The miner is open source and the image pins a signed upstream release. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-25.
- You can mine with a public Monero address without identifying yourself by name. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/xmrig.md), checked 2026-11-25.

<a id="anyone-protocol"></a>

### Anyone Protocol

**Grade D**, 8 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Anyone Protocol](guides/anyone-protocol.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Fair | Anyone reported distributing delayed relay rewards. It later reported a separate claim backlog. |
| Payout terms | Poor | Earns nothing without 100 ANYONE locked for 180 days |
| Account safety | Unknown | The protocol uses relay identities. We found too little evidence about what happens to earned rewards if a relay is removed. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub builds its own image from published relay software |
| Traffic transparency | Poor | Relays other people's traffic unvetted, exits draw abuse |
| Privacy | Good | Open-source fork of Tor, under Tor's licence |
| Identity checks | Good | No account to sign up for, only a wallet |
| Support | Unknown | Anyone lists Discord, Telegram, and email tickets. We found too little evidence on how quickly they are answered. |
| Earnings realism | Unknown | Anyone documents how it calculates relay rewards. We found no comparable reports of one home relay’s earnings. |
| Longevity | Fair | The Foundation for Anyone operates the protocol. The project rebranded from ATOR in 2024. |

**Cons**

- A relay earns nothing unless 100 ANYONE is locked for it for at least 180 days, and each reward claim is signed in your wallet. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- It relays other people's traffic by design, with no vetting of who they are; exit relays attract abuse complaints. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- The project rebranded from ATOR to Anyone in 2024. [Source](https://docs.anyone.io/resources/roadmap), checked 2026-12-03.
- Anyone distributed a second catch-up airdrop for relay rewards. [Source](https://t.me/anyonedevelopment/242?embed=1), checked 2026-12-03.
- Anyone later reported a backlog of reward claims after redeploying its dashboard. [Source](https://t.me/anyonedevelopment/258?embed=1), checked 2026-12-03.
- The relay's identity, IP and uptime are published to the network directory, and any ContactInfo you set is public for good. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.

**Pros**

- There is no account to sign up for. A relay needs only a wallet, with no identity check. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- The relay software is a published fork of Tor, under Tor's licence. [Source](https://github.com/anyone-protocol/ator-protocol), checked 2026-11-04.
- CashPilotClub builds its own image from Anyone's published relay software, which needs no account. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- The terms name the Foundation for Anyone as the operator. [Source](https://www.anyone.io/terms), checked 2026-12-03.

<a id="bitping"></a>

### Bitping

**Grade D**, 8 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Bitping](guides/bitping.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the node payout help, the Solana transition and user discussions. We found too few reports of cashing out under the current system. |
| Payout terms | Poor | Crypto only, and unclaimed earnings can expire after 12 months. |
| Account safety | Unknown | The terms allow withholding rewards obtained through a breach. We found no pattern of bans at cash-out or a rule guaranteeing payment of the remaining earnings. |
| Fit with how CashPilotClub runs it | Good | Help says servers and Docker containers are supported |
| Traffic transparency | Good | Bitping identifies its customers’ uses and explains its checks and restrictions. |
| Privacy | Fair | The node privacy policy covers a broad set of device data and diagnostics. |
| Identity checks | Good | Only a Solana address per withdrawal |
| Support | Unknown | We checked the help site and public user discussions. We found no pattern of support replies or unanswered tickets. |
| Earnings realism | Unknown | The node help explains how rates and demand vary by location. We found no recent typical earnings for one home connection. |
| Longevity | Fair | Bitping Pte. Ltd. operates the service, which started as UptimeSV. |

**Cons**

- Withdrawals are paid in Solana (SOL), to an address you type into each request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bitping.yml), checked 2026-11-04.
- Bitping's help says a withdrawal to a new, empty Solana wallet may fail until you fund that wallet with a little SOL yourself. [Source](https://bitping.com/help/nodes/troubleshooting-solana-payouts), checked 2026-11-04.
- Bitping can forfeit earnings left unclaimed for more than a year after giving at least 30 days’ notice. [Source](https://bitping.com/terms), checked 2026-12-03.
- Bitping collects node location, bandwidth and hardware details. It can retrieve diagnostic logs remotely. [Source](https://bitping.com/privacy), checked 2026-12-03.
- UptimeSV rebranded to Bitping in 2020. [Source](https://coingeek.com/bitping-is-open-for-business-500-users-in-less-than-a-week/), checked 2026-12-03.

**Pros**

- Bitping's help says servers and Docker containers are supported. [Source](https://bitping.com/help/nodes/installing-the-node), checked 2026-11-04.
- A withdrawal needs only a Solana address typed into the request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bitping.yml), checked 2026-11-04.
- Bitping markets its network to development and IT teams for services such as uptime monitoring and browser testing. [Source](https://bitping.com/), checked 2026-12-03.
- Bitping can verify new or high-volume customers’ identities or businesses. Its terms prohibit spam, phishing and unauthorized testing. [Source](https://bitping.com/terms), checked 2026-12-03.

<a id="grass"></a>

### Grass

**Grade D**, 8 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Grass](guides/grass.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | First airdrop reached nearly 1.5 million claiming addresses |
| Payout terms | Poor | Stage 2 pays in USDC and unclaimed rewards expire. |
| Account safety | Fair | We did not establish a recurring pattern of forfeitures at cash-out. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Grass. Use the app or browser extension. |
| Traffic transparency | Good | Grass's network policy limits traffic to approved uses and bans unlawful activity. |
| Privacy | Fair | Grass's privacy policy allows collection of account data, device identifiers, usage details and crash analytics. |
| Identity checks | Unknown | Grass describes on-chain claims and checks by third-party cash-out services. We did not confirm what checks Grass itself requires for a claim. |
| Support | Unknown | The public Grass reviews we checked did not establish a pattern of unanswered tickets. |
| Earnings realism | Poor | Node operators reported small season 2 estimates |
| Longevity | Fair | Grass previously operated under the name GetGrass. |

**Cons**

- Rewards come only through airdrop seasons. Long-running node operators reported small season 2 estimates. [Source](https://www.coingabbar.com/en/crypto-currency-news/grass-airdrop-season-2-claim-date-wallet-launch-price), checked 2026-11-04.
- The first airdrop drew a backlash over small rewards per point, diluted across more than two million users. [Source](https://beincrypto.com/grass-airdrop-sparks-outrage/), checked 2026-11-04.
- Grass retains Stage 2 rewards that go unclaimed after 22 January 2027. [Source](https://www.grass.io/learn/how-your-stage-2-rewards-allocation-works/), checked 2026-12-03.
- Grass pays Stage 2 rewards in USDC. On-chain claims can incur network fees. [Source](https://www.grass.io/learn/how-your-stage-2-rewards-allocation-works/), checked 2026-12-03.
- Grass's terms say users may lose earned rewards when an account is suspended or deleted. [Source](https://www.grass.io/terms-and-conditions/), checked 2026-12-03.
- Grass's privacy policy allows collection of account data, device identifiers, usage details and crash analytics. [Source](https://www.grass.io/privacy-policy/), checked 2026-12-03.
- Grass previously operated under the name GetGrass. [Source](https://www.grass.io/learn/is-grass-safe-what-the-app-accesses-and-what-it-never-touches/), checked 2026-12-03.
- Grass's general terms do not address running its app in a container or on a server. [Source](https://www.grass.io/terms-and-conditions/), checked 2026-12-03.

**Pros**

- The first airdrop reached nearly 1.5 million claiming addresses. [Source](https://www.theblock.co/post/323805/grass-becomes-most-distributed-solana-airdrop-as-nearly-1-5-million-addresses-claim-tokens), checked 2026-11-04.
- Grass verifies business customers and reviews their proposed uses before granting access. [Source](https://www.grass.io/network-use-policy/), checked 2026-12-03.
- Grass's network policy limits traffic to approved uses and bans unlawful activity. [Source](https://www.grass.io/network-use-policy/), checked 2026-12-03.
- Grass OpCo Ltd. is the app's named legal entity. [Source](https://www.grass.io/learn/is-grass-safe-what-the-app-accesses-and-what-it-never-touches/), checked 2026-12-03.

<a id="nosana"></a>

### Nosana

**Grade D**, 8 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-04. Setup guide: [Nosana](guides/nosana.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Nosana’s launch and rewards documentation and searched host reports. We could not establish how regularly payouts arrive on time. |
| Payout terms | Fair | Each host locks a NOS stake sized to its GPU price |
| Account safety | Unknown | Nosana’s terms list grounds for suspension. We found no matching host reports or clear evidence on earned rewards after suspension. |
| Fit with how CashPilotClub runs it | Good | Set up the GPU host separately. Nosana now recommends its host service, which replaces the standalone container setup. |
| Traffic transparency | Fair | Nosana describes how customers submit GPU jobs. Its terms do not explain how it screens clients. |
| Privacy | Unknown | We checked the privacy policy and the public host agent and node repositories. We could review the source, but could not verify the licenses for the current host agent and node. |
| Identity checks | Good | Nosana describes Solana wallet payments and says it does not currently verify identities. |
| Support | Unknown | Nosana directs hosts to Discord for claims and staking issues. Its support page and our ticket records do not establish how often tickets are answered. |
| Earnings realism | Fair | Paid in NOS, dollar value moves with token and demand |
| Longevity | Fair | Nosana opened its public GPU marketplace in January 2025. |

**Cons**

- Each host must lock a NOS stake sized to its GPU's hourly price. [Source](https://github.com/nosana-ci/network-proposals/blob/main/nnp/NNP-0001-tokenomics.md), checked 2026-11-04.
- Hosts are paid in NOS, so dollar earnings move with the token and with demand for their card. [Source](https://solanacompass.com/projects/nosana), checked 2026-11-04.
- Nosana describes how customers submit GPU jobs. Its terms do not explain how it screens clients. [Source](https://www.nosana.com/terms-and-conditions/), checked 2026-12-03.
- Nosana opened its public GPU marketplace in January 2025. [Source](https://nosana.com/blog/from-solana-depin-to-developer-ready-gpu-cloud/), checked 2026-12-03.

**Pros**

- Nosana documents a container image for the standalone GPU node. [Source](https://learn.nosana.com/hosts/grid-run.html), checked 2026-12-03.
- Nosana describes Solana wallet payments and says it does not currently verify identities. [Source](https://www.nosana.com/privacy-policy/), checked 2026-12-03.

<a id="proxybase-xyz"></a>

### ProxyBase Markets

**Grade D**, 8 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [ProxyBase Markets](guides/proxybase-xyz.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The marketplace advertises on-chain withdrawals. We found no independent confirmation of a seller payout. |
| Payout terms | Fair | USDC on Tempo Chain, to an EVM address whose key you hold |
| Account safety | Unknown | There is no account to create. The seller CLI creates a wallet. The buyer terms discuss suspending access, but we found no policy on what happens to a seller’s earnings. |
| Fit with how CashPilotClub runs it | Good | Own client image, accepts datacentre connections |
| Traffic transparency | Fair | Sold as a SOCKS5 proxy, no buyer checks described |
| Privacy | Good | The official bandwidth-seller CLI publishes its Rust source under the MIT license. |
| Identity checks | Good | Earn page says no KYC, $1 payout |
| Support | Unknown | No reports found. |
| Earnings realism | Unknown | The marketplace lists its seller rates. We found no independent home usage figures to compare with those rates. |
| Longevity | Unknown | The terms identify ProxyBase XYZ LLC. We could not verify when its marketplace began operating. |

**Cons**

- Payouts are USDC on Tempo Chain, to any EVM address whose key you hold. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase-xyz.yml), checked 2026-11-04.
- Your connection is sold as a SOCKS5 proxy to marketplace buyers; we found no description of how buyers are checked. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase-xyz.yml), checked 2026-11-04.

**Pros**

- Its own earn page is titled as needing no KYC, with a $1 payout. Checked 2026-11-04.
- ProxyBase publishes its own client image and accepts datacentre connections. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase-xyz.yml), checked 2026-11-04.
- The official CLI that sells bandwidth has publicly inspectable source code. [Source](https://github.com/proxybasehq/proxybase-cli), checked 2026-12-03.
- The seller CLI declares the MIT license. [Source](https://raw.githubusercontent.com/proxybasehq/proxybase-cli/main/Cargo.toml), checked 2026-12-03.

<a id="proxyrack"></a>

### ProxyRack

**Grade D**, 8 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [ProxyRack](guides/proxyrack.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the Peer help, peer-specific reviews and a GitHub payout thread. One peer reported a late payout. Reports about the proxy sales business do not establish the Peer Program’s payout record. |
| Payout terms | Poor | Peer Program rules let ProxyRack keep accrued earnings for device-limit or account-rule violations. |
| Account safety | Fair | ProxyRack can suspend or terminate a Peer Program account and keep accrued earnings for policy violations. |
| Fit with how CashPilotClub runs it | Good | Own Docker image, proxyrack/pop, datacentre IPs accepted |
| Traffic transparency | Good | ProxyRack describes buyer uses, identity checks and restrictions on abusive traffic. |
| Privacy | Unknown | We checked the website privacy policy and the Peer help. The policy covers the website, and the help does not list what data the Peer client collects. |
| Identity checks | Fair | Tremendous fulfills Peer Program payouts. Its PayPal option in India requires account verification. |
| Support | Unknown | We checked Peer reviews and a GitHub payout discussion. We found too few independent reports of replies or unanswered tickets. |
| Earnings realism | Unknown | The Peer help publishes per-gigabyte rates and says demand varies. We found no typical earnings for a home connection. |
| Longevity | Good | Secure Privacy Group Limited runs ProxyRack, which dates its proxy service to 2014. |

**Cons**

- ProxyRack can withhold accrued Peer Program earnings if you break its device-limit or single-account rules. [Source](https://help.proxyrack.com/en/articles/13830908-device-limit-single-account-policy), checked 2026-12-03.
- ProxyRack's help centre says removing a device takes that device's earnings off your account, and they come back only if the same device is added again. [Source](https://help.proxyrack.com/en/articles/6532814-my-earnings-were-removed), checked 2026-11-04.
- ProxyRack can suspend or end a Peer Program account and keep accrued earnings for device-limit or account-rule violations. [Source](https://help.proxyrack.com/en/articles/13830908-device-limit-single-account-policy), checked 2026-12-03.
- ProxyRack pays through Tremendous. [Source](https://help.proxyrack.com/en/articles/9722403-what-is-the-payout-rate-for-the-peer-program), checked 2026-12-03.
- Tremendous requires PayPal account verification for PayPal payouts in India. [Source](https://help.tremendous.com/hc/en-us/articles/42059631516947-Reward-options-in-India), checked 2026-12-03.

**Pros**

- ProxyRack publishes its own Docker image, proxyrack/pop, and accepts datacentre IPs at a lower rate. [Source](https://hub.docker.com/r/proxyrack/pop), checked 2026-11-04.
- ProxyRack markets residential connections for web scraping, search analysis and ad verification. [Source](https://www.proxyrack.com/blog/best-residential-proxies/), checked 2026-12-03.
- ProxyRack says it verifies customer identities and monitors for misuse. It forbids trying stolen login details. [Source](https://help.proxyrack.com/en/articles/11325454-committed-to-ethical-and-secure-proxy-services), checked 2026-12-03.
- ProxyRack’s terms name Secure Privacy Group Limited as the company behind the service. [Source](https://www.proxyrack.com/terms-of-use/), checked 2026-12-03.
- ProxyRack says it has run proxy networks since 2014. [Source](https://www.proxyrack.com/about/), checked 2026-12-03.

<a id="storj"></a>

### Storj

**Grade D**, 8 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Storj](guides/storj.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Fair | Storj reported completing September payouts. July operator payments remained on hold in November. |
| Payout terms | Fair | 75%, 50%, 25% held over nine months, half back in month 16 |
| Account safety | Fair | Disqualified nodes forfeit the held portion of their fees. |
| Fit with how CashPilotClub runs it | Fair | Storj publishes a Docker image. Its operator terms allow one node per public internet address. |
| Traffic transparency | Fair | Encrypted fragments, no IP routing, customers not described |
| Privacy | Good | Open-source node software (AGPL-3.0) |
| Identity checks | Fair | Storj can require tax documentation before paying some node operators. |
| Support | Unknown | We checked Storj's node support portal and forum. The provider offers direct tickets, but we could not verify typical reply times. |
| Earnings realism | Unknown | We checked published storage rates and node forum discussions. We could not verify typical earnings for a new home node. |
| Longevity | Poor | Storj Labs filed for Chapter 11 in July 2026 |

**Cons**

- CoinDesk reported on 27 July 2026 that Storj Labs had filed for Chapter 11 bankruptcy protection. [Source](https://www.coindesk.com/business/2026/07/27/cloud-data-firm-storj-files-for-chapter-11-extending-a-week-of-crypto-failures-token-slides-16), checked 2026-11-04.
- A new node has 75%, then 50%, then 25% of its earnings held in its first nine months; half comes back in month 16 and the rest only on a graceful exit. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/storj.md), checked 2026-11-04.
- Customers store encrypted file fragments and nobody routes traffic through your IP, but we did not find where Storj says who the customers are or how they are checked. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/storj.yml), checked 2026-11-04.
- Disqualified nodes forfeit their held fees. [Source](https://www.storj.io/legal/supplier-terms-conditions/), checked 2026-12-03.
- Some node operators must submit a W-8 tax form before receiving payouts. [Source](https://www.storj.io/legal/supplier-terms-conditions/), checked 2026-12-03.
- Storj said in November that July operator payments were still held pending a bankruptcy court decision. [Source](https://forum.storj.io/t/why-should-snos-use-ge-if-completed-exits-aren-t-paid/32502/35), checked 2026-12-03.
- Storj's operator terms allow only one node per public internet address. [Source](https://www.storj.io/legal/supplier-terms-conditions/), checked 2026-12-03.

**Pros**

- The storage node software is open source under the AGPL-3.0. [Source](https://github.com/storj/storj), checked 2026-11-04.
- Storj publishes its own Docker image, storjlabs/storagenode. [Source](https://hub.docker.com/r/storjlabs/storagenode), checked 2026-11-04.
- Storj confirmed it completed the September 2026 payout using USDC. [Source](https://forum.storj.io/t/2026-september-payment-is-finished/32920), checked 2026-12-03.

<a id="theta-edge"></a>

### Theta Edge Node

**Grade D**, 8 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Theta Edge Node](guides/theta-edge.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Theta documents monthly distributions. We found beta-era reports of delayed or partial transfers, but not enough current reports to grade the production client. |
| Payout terms | Fair | Standard node work earns TFUEL. Staking is optional and applies to Elite nodes. |
| Account safety | Unknown | We checked the Edge Node setup and searched operator reports. We found no clear current evidence about account closures and unpaid earnings. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Theta Edge Node. Theta Labs offers its own desktop app and Linux container. |
| Traffic transparency | Fair | Theta describes video relaying, transcoding and rendering jobs. The Edge Node release gives no details about screening the buyers of that work. |
| Privacy | Unknown | Theta documents its local wallet. We did not find a data policy specific to Edge Node or published source for the client. |
| Identity checks | Good | Theta’s setup and wallet documentation show how node operators send TFUEL to another wallet. |
| Support | Unknown | Theta has a support form. We found too few reports to assess response times. |
| Earnings realism | Unknown | We checked the Edge Node job and reward documentation. One forum report fell below the evidence threshold, and we found no representative comparison for a home node. |
| Longevity | Good | Theta Labs moved the same Edge Node client out of beta in 2026. |

**Cons**

- Theta pays Edge Node operators in TFUEL. [Source](https://blog.thetatoken.org/theta-edge-node-enters-full-release/), checked 2026-12-03.
- Theta describes video relaying, transcoding and rendering jobs. The Edge Node release gives no details about screening the buyers of that work. [Source](https://blog.thetatoken.org/theta-edge-node-enters-full-release/), checked 2026-12-03.

**Pros**

- Theta Labs publishes an official Docker image for running Edge Node on Linux. [Source](https://docs.thetatoken.org/docs/theta-edge-node-run-with-docker), checked 2026-12-03.
- Theta’s setup and wallet documentation show how node operators send TFUEL to another wallet. [Source](https://blog.thetatoken.org/theta-elite-edge-node-v3-0-6-released-to-enable-mainnet-3-0-features/), checked 2026-12-03.
- Theta Labs published Edge Node v3.0.6 in 2021. [Source](https://blog.thetatoken.org/theta-elite-edge-node-v3-0-6-released-to-enable-mainnet-3-0-features/), checked 2026-12-03.
- Theta Labs, Inc. is the named company behind Theta’s edge computing technology. [Source](https://patents.google.com/patent/US20220156776A1/en), checked 2026-12-03.
- Theta Labs moved the same Edge Node client out of beta in 2026. [Source](https://blog.thetatoken.org/theta-edge-node-enters-full-release/), checked 2026-12-03.

<a id="clore-ai"></a>

### Clore.ai

**Grade D**, 7 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Clore.ai](guides/clore-ai.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Clore’s host fee guide and user reports. The reports we found concerned deposits or staking, with too little evidence about withdrawals of host earnings. |
| Payout terms | Fair | Crypto only, low minimums, an extra 15% fee on non-CLORE rentals |
| Account safety | Fair | Sole-discretion termination; forfeiture on prohibited use; no pattern of reports found |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Clore.ai. Install Clore’s hosting agent on your GPU server. |
| Traffic transparency | Fair | Forbidden uses listed; how renters are checked is not described |
| Privacy | Unknown | Clore’s public agent repository describes hardware monitoring. We could not verify an open-source licence or a complete list of data the agent collects. |
| Identity checks | Fair | No KYC for basic use; identity checks possible for large withdrawals |
| Support | Unknown | Clore offers direct and community support. The user reports we checked did not establish a pattern for host tickets. |
| Earnings realism | Fair | Earns only while rented; Clore publishes ceilings, not averages |
| Longevity | Poor | No named legal entity in the terms or privacy policy |

**Cons**

- Neither the terms nor the privacy policy name a legal entity, and the terms leave the governing jurisdiction to a later version. [Source](https://docs.clore.ai/legal/terms-of-service), checked 2026-11-27.
- Clore may suspend or close an account at its sole discretion, and a prohibited use can lead to forfeiture of funds. [Source](https://docs.clore.ai/legal/terms-of-service), checked 2026-11-27.
- Payouts are crypto only (CLORE, BTC, USDT or USDC), and Clore takes an extra 15% of a rental the renter pays in BTC, USDT or USDC, unless the host locks CLORE to cut it. [Source](https://docs.clore.ai/for-hosts/host-fees), checked 2026-11-27.
- A host is paid only for rented minutes, and the earnings Clore quotes for an RTX 4090 are a ceiling for a single card. Checked 2026-11-27.
- Basic use needs no KYC, but Clore may ask for identity verification for large withdrawals or compliance cases. [Source](https://docs.clore.ai/help/faq), checked 2026-11-27.
- Renters run any public Docker image on your machine. The terms list forbidden uses (malware, DDoS, CSAM and more), but we found no description of how renters are checked. [Source](https://docs.clore.ai/legal/terms-of-service), checked 2026-11-27.

**Pros**

- Clore keeps 5% of an on-demand rental (1.25% on spot) when the renter pays in CLORE, with no extra fee. [Source](https://docs.clore.ai/for-hosts/host-fees), checked 2026-11-27.
- Clore documents installing its hosting agent on an Ubuntu GPU server. [Source](https://docs.clore.ai/for-hosts/installing-clore-hosting/installing-clore-hosting-ubuntu.md), checked 2026-12-03.

<a id="helium"></a>

### Helium

**Grade D**, 7 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Helium](guides/helium.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Rewards are paid on-chain; we found no pattern of missing rewards. |
| Payout terms | Fair | Network rewards are paid in HNT. Claiming them is a Solana transaction with a small fee. |
| Account safety | Unknown | Helium's terms say a Hotspot suspected of gaming can be put on a ban list that stops it earning rewards. They do not say what happens to rewards earned before; we found no pattern of balances kept. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Helium. Set up hotspot hardware yourself. Helium also documents a server that manages multiple IoT gateways. |
| Traffic transparency | Fair | Helium names LoRaWAN and mobile carrier offload. It documents how mobile clients authenticate, with less detail on vetting IoT buyers. |
| Privacy | Good | Open-source gateway software (Apache-2.0) |
| Identity checks | Unknown | The wallet docs describe self-custody. Helium Plus can request identification and tax forms, and we did not verify a single rule for all hotspot payouts. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | PoC rewards retired 6 July 2026, now paid only for data carried |
| Longevity | Fair | Reward model changed by vote, CEO left, HNT fell about 96% |

**Cons**

- HIP 149 retired Proof-of-Coverage rewards on 6 July 2026; IoT hotspots now earn only for data they carry, and more than 114,000 of them carried none. [Source](https://heliumgeek.com/faq/what-is-hip149.html), checked 2026-11-04.
- Helium's reward model has changed by vote several times, its CEO stepped down, and HNT fell about 96%. [Source](https://crypto.news/helium-ceo-amir-haleem-steps-down-as-hnt-token-extends-96-crash/), checked 2026-11-04.
- Helium documents data transfer on its IoT and Mobile networks but gives limited detail on how it vets network customers. [Source](https://docs.helium.com/tokens/data-credit/), checked 2026-12-03.
- Helium network rewards are paid in HNT on Solana. [Source](https://docs.helium.com/tokens/hnt-token/), checked 2026-12-03.

**Pros**

- The hotspot gateway software is open source under the Apache-2.0 licence. [Source](https://github.com/helium/gateway-rs), checked 2026-11-04.
- Helium publishes a server setup for running multiple LoRaWAN gateways as reward-earning hotspots. [Source](https://docs.helium.com/iot/onboard-a-hotspot/server/), checked 2026-12-03.

<a id="idlepay"></a>

### IdlePay

**Grade D**, 7 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [IdlePay](guides/idlepay.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked IdlePay’s payout docs and looked for user reports. We found no independently verified payout. |
| Payout terms | Poor | IdlePay pays in USDT. Its processor deducts a fee that varies by network. |
| Account safety | Fair | The terms let IdlePay keep the balance in some breaches |
| Fit with how CashPilotClub runs it | Good | Official Docker image, datacenter addresses accepted |
| Traffic transparency | Fair | Names the uses, not how customers are vetted |
| Privacy | Fair | Closed-source client, destination metadata collected |
| Identity checks | Fair | ID and selfie may be asked at any time |
| Support | Unknown | IdlePay provides tickets in its dashboard. We found no pattern of ticket outcomes. |
| Earnings realism | Unknown | IdlePay publishes per-GB rates. We found no measured earnings from one home connection to compare. |
| Longevity | Fair | The current terms name IdlePay LLC. Its domain was registered in May 2025. |

**Cons**

- IdlePay pays only in USDT. The typical TRC-20 fee takes 30% of the $10 minimum withdrawal. [Source](https://idlepay.io/docs/payouts), checked 2026-12-03.
- IdlePay reviews each payout manually. Confirming a new payout address pauses withdrawals for 48 hours. [Source](https://idlepay.io/docs/payouts), checked 2026-12-03.
- The terms let IdlePay close the account and forfeit its earnings when identity documents or a Letter of Authorization are false, and reverse earnings it judges were produced in breach. [Source](https://idlepay.io/terms), checked 2026-11-28.
- The terms let IdlePay ask for a government ID, a selfie or liveness check and proof of address at any time, for example before a withdrawal once lifetime payouts pass a threshold, and pause withdrawals until it is done. [Source](https://idlepay.io/terms), checked 2026-11-28.
- The Bandwidth Sharing Agreement names the kinds of customers (web data collection, price and ad verification, testing) and says they are vetted, but does not list them or say how they are checked. [Source](https://idlepay.io/sharing-agreement), checked 2026-11-28.
- The client is published as binaries only, and the privacy policy says IdlePay records each connection's destination host and port, bytes and times. [Source](https://idlepay.io/privacy), checked 2026-11-28.
- The current IdlePay domain was registered in May 2025. [Source](https://rdap.identitydigital.services/rdap/domain/idlepay.io), checked 2026-12-03.

**Pros**

- IdlePay publishes its own multi-arch Docker image with fixed version tags, and its rules say datacenter addresses are welcome at their own rate. [Source](https://idlepay.io/docs/docker), checked 2026-11-28.
- The sharing agreement says your local network, private address ranges, the host itself and outgoing mail ports are always blocked, on IdlePay's servers and again in the app. [Source](https://idlepay.io/sharing-agreement), checked 2026-11-28.
- IdlePay’s terms identify its operator as IdlePay LLC, a Wyoming company. [Source](https://idlepay.io/terms), checked 2026-12-03.

<a id="nodle"></a>

### Nodle

**Grade D**, 7 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Nodle](guides/nodle.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | App Store reports describe trouble bridging tokens already credited on Polkadot. We found no repeated pattern of delayed or missing payouts under the current ZKsync system. |
| Payout terms | Fair | Crypto only (NODL on ZKsync Era); the claim fee is paid in available NODL; no minimum published |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Nodle; you use its own phone app. Its EULA says nothing about servers or containers. |
| Traffic transparency | Fair | Names the uses (asset tags, fleets, logistics) in general terms; no customer checks described |
| Privacy | Fair | A privacy policy covers it; it collects location, IP and MAC address |
| Identity checks | Good | Nodle documents a wallet-only setup for app rewards. |
| Support | Unknown | Nodle staff replies on the App Store point users to email support. We did not verify a pattern of ticket response times. |
| Earnings realism | Poor | One reviewer earned very little over three to four years |
| Longevity | Fair | Nodle International is named in the EULA. Its network relaunched on ZKsync after running on Polkadot. |

**Cons**

- One reviewer reports very little earned over three to four years; others report daily earnings falling sharply. [Source](https://www.appbrain.com/app/nodle-cash-simple-earning-app/io.nodle.cash), checked 2026-11-04.
- Rewards are NODL tokens only. Claiming pending rewards needs a little available NODL to pay the fee. [Source](https://paragraph.com/@nodle/crypto-101-or-e3-gas-fees-blobs-and-layers), checked 2026-12-03.
- Nodle names the kinds of customers that use phone sightings, such as asset tracking and fleet recovery. It does not say how it checks them. [Source](https://www.nodle.com/post/nodle-and-gozem-bring-a-phone-powered-asset-network-to-west-and-central-africa), checked 2026-12-03.
- Its privacy policy says the app collects location data with timestamps and your device's IP and MAC addresses. [Source](https://www.nodle.com/privacy), checked 2026-12-03.
- Nodle moved its network and token to ZKsync and ended support for its former Polkadot chain. [Source](https://paragraph.com/@nodle/nodle-bids-farewell-to-polkadot), checked 2026-12-03.
- Its terms say nothing about running it on a server or in a container. [Source](https://www.nodle.com/eula), checked 2026-12-03.

**Pros**

- The app’s reward setup requires creating a wallet. The documented flow lists no identity check. [Source](https://docs.nodle.com/nodle-app), checked 2026-12-03.

<a id="proxylite"></a>

### ProxyLite

**Grade D**, 7 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [ProxyLite](guides/proxylite.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked ProxyLite’s payout FAQ, user agreement and public reports. The published processing times differ, and we found no repeated confirmation of actual payouts. |
| Payout terms | Poor | The published app agreement allows forfeiture of dashboard funds when ProxyLite ends the agreement over a violation. |
| Account safety | Fair | The app agreement allows ProxyLite to block an account and keep its funds if it terminates the agreement for a violation. |
| Fit with how CashPilotClub runs it | Good | Own Docker image, accepts datacentre connections |
| Traffic transparency | Fair | ProxyLite says partners use the connection for surveys. It does not explain how it screens partners. One third-party installer warns of spam traffic. We could not corroborate that warning. |
| Privacy | Fair | ProxyLite’s mobile privacy policy lists device identifiers, traffic and account data. |
| Identity checks | Unknown | We checked ProxyLite’s payout FAQ and privacy policy. They do not establish the checks required for the currently available withdrawal methods. |
| Support | Unknown | The FAQ points to a VK group for help. We found too few public replies or user reports to judge whether support answers. |
| Earnings realism | Unknown | ProxyLite says earnings vary by location and demand. We did not find a measured range for home connections. |
| Longevity | Good | ProxyLite names a registered sole proprietor and has published that name since at least 2022. |

**Cons**

- ProxyLite’s app agreement lets it keep dashboard funds if it ends the agreement over a violation of the agreement or Russian law. [Source](https://app.proxylite.ru/legal/proxylite_android_user_agreement.pdf), checked 2026-12-03.
- ProxyLite’s app agreement allows it to block accounts without explanation and keep dashboard funds if it ends the agreement over a violation. [Source](https://app.proxylite.ru/legal/proxylite_android_user_agreement.pdf), checked 2026-12-03.
- ProxyLite says companies use the network for surveys. It does not say how it checks those companies. Checked 2026-12-03.
- ProxyLite’s mobile app policy allows it to collect traffic logs, device identifiers and account details such as date of birth. [Source](https://proxylite.ru/privacy_policy.php?lang=en), checked 2026-12-03.

**Pros**

- A $5 minimum, by crypto or PayPal. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxylite.yml), checked 2026-11-04.
- ProxyLite publishes a Docker image, proxylite/proxyservice, and accepts datacentre connections at a lower rate. [Source](https://hub.docker.com/r/proxylite/proxyservice), checked 2026-11-04.
- ProxyLite names registered sole proprietor Ilya Petrov as its operator. The terms date to 2022. [Source](https://app.proxylite.ru/legal/proxylite_android_user_agreement.pdf), checked 2026-12-03.
- ProxyLite’s website dates the service to 2021. Checked 2026-12-03.

<a id="titan"></a>

### Titan Network

**Grade D**, 7 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Titan Network](guides/titan.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Titan’s reward guide and looked for confirmed withdrawals. We found no pattern of timely or missed payments. |
| Payout terms | Poor | Titan lists token withdrawals to compatible wallets. Its terms also allow unpaid rewards to be forfeited. |
| Account safety | Fair | Titan can keep unpaid or locked rewards when it terminates an account. |
| Fit with how CashPilotClub runs it | Good | CashPilotClub does not run Titan. Set up the official app or node yourself. |
| Traffic transparency | Fair | Titan’s whitepaper describes checks for distributed crawler applications. The published general buyer checks are incomplete. |
| Privacy | Fair | Titan’s app privacy notice lists hardware details, location, usage and network activity. |
| Identity checks | Unknown | Titan’s terms permit risk-based identity checks. We could not verify what a standard withdrawal requires. |
| Support | Unknown | Titan lists community and direct support channels. We found no pattern of response times. |
| Earnings realism | Poor | Galileo testnet nodes earned TNT4 only by completing assigned tasks. |
| Longevity | Good | Titan dates its project to 2021 and names the Cayman Islands operator in its terms. |

**Cons**

- Titan's Galileo testnet paid node rewards in TNT4. An online node earned nothing without an assigned task. [Source](https://titannet.gitbook.io/titan-network-en/galileo-testnet/f.a.q./how-to-increase-node-rewards), checked 2026-11-04.
- Titan’s terms let it keep accrued unpaid rewards when it closes an account. [Source](https://www.titannet.io/titan_terms_of_use.html), checked 2026-12-03.
- Titan documents withdrawals in TNT to compatible crypto wallets. Checked 2026-12-03.
- Titan can close accounts and keep accrued unpaid or locked rewards. [Source](https://www.titannet.io/titan_terms_of_use.html), checked 2026-12-03.
- Titan lists enterprise uses such as content delivery and web data collection. Its terms leave general buyer checks unexplained. [Source](https://www.titannet.io/titan_terms_of_use.html), checked 2026-12-03.
- Titan’s app privacy notice covers device details, location, diagnostics and network activity. [Source](https://www.titannet.io/titan_privacy_notice.html), checked 2026-12-03.

**Pros**

- Titan’s terms list servers among the devices on which its software can run. [Source](https://www.titannet.io/titan_terms_of_use.html), checked 2026-12-03.
- Titan traces the project to 2021, when it began building a Filecoin retrieval and delivery layer. [Source](https://titannet.gitbook.io/titan-network-en), checked 2026-12-03.
- Titan’s terms identify Titan Network as a company incorporated in the Cayman Islands. [Source](https://www.titannet.io/titan_terms_of_use.html), checked 2026-12-03.

<a id="antgain"></a>

### AntGain

**Grade F**, 6 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-09. Setup guide: [AntGain](guides/antgain.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We searched for AntGain payout proof, withdrawal reports, reviews and scam reports on Reddit, Trustpilot, YouTube, Telegram and X. We found only AntGain's own pages and one Docker setup blog whose author had not withdrawn yet. |
| Payout terms | Fair | Crypto only, from $5. The networks, fees and times show only in the account. |
| Account safety | Unknown | The terms let AntGain suspend participation to investigate abuse and do not say what happens to the balance. We found no reports of banned accounts either way. |
| Fit with how CashPilotClub runs it | Good | Official multi-arch Docker image, servers documented, hosting IPs accepted |
| Traffic transparency | Poor | Does not say who uses the connection, or what for |
| Privacy | Fair | Closed-source client, node data not listed in the privacy policy |
| Identity checks | Good | Email sign-up and a wallet address; no ID check published |
| Support | Unknown | AntGain offers a contact form, dashboard tickets and an email address. We found no pattern of ticket outcomes. |
| Earnings realism | Unknown | AntGain publishes no rate and no earnings figure. We found no measured earnings from one home connection. |
| Longevity | Poor | No company is named anywhere. The domain was registered in September 2025. |

**Cons**

- AntGain names no company, address or jurisdiction in its terms, privacy policy, About or Contact pages. The only contacts are a support form and an email address. [Source](https://antgain.app/terms), checked 2026-12-09.
- The AntGain domain was registered on 8 September 2025. [Source](https://pubapi.registry.google/rdap/domain/antgain.app), checked 2026-12-09.
- The terms describe a bandwidth-sharing service that makes your internet capacity available, but neither they nor the help pages say who uses that capacity, what for, or how those customers are checked. [Source](https://antgain.app/terms), checked 2026-12-09.
- AntGain pays only in crypto, with a $5 minimum per withdrawal. The networks, fees and processing times are shown only in the account, and the FAQ says availability may vary. [Source](https://docs.antgain.app/faq), checked 2026-12-09.
- The terms say rates, payout methods, withdrawal thresholds, processing times and referral terms can change, and point to the account for the current details. [Source](https://antgain.app/terms), checked 2026-12-09.
- The client is published as binaries only, and the privacy policy does not list what the node reports about your device and connection. It says the fields and retention periods vary by service. [Source](https://antgain.app/privacy), checked 2026-12-09.

**Pros**

- AntGain publishes its own multi-arch Docker image with version tags, with a guide for running it on a Linux, macOS or NAS host. [Source](https://docs.antgain.app/node/docker), checked 2026-12-09.
- The FAQ says hosting addresses are labelled Hosting and the label can change which earning rules apply. They are not refused. [Source](https://docs.antgain.app/faq), checked 2026-12-09.
- A withdrawal asks only for a payout network, a wallet address and an amount. Sign-up takes an email and a code, or a Google or GitHub sign-in. [Source](https://docs.antgain.app/faq), checked 2026-12-09.

<a id="unmineable"></a>

### unMineable (CPU mining, paid in your coin)

**Grade F**, 6 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [unMineable (CPU mining, paid in your coin)](guides/unmineable.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Trustpilot has both reports of payments arriving and older missing-payment reports. We did not find a consistent current pattern for the address-based pool. |
| Payout terms | Poor | The coin’s threshold still applies. The terms allow unMineable to clear rewards after six months without a new credit. |
| Account safety | Unknown | The terms permit account suspensions and payout reviews. We did not find terms or repeated reports showing what happens to earned funds after a ban. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub runs XMRig on Linux. unMineable’s Linux setup guide lists XMRig as supported. |
| Traffic transparency | Good | The miner submits shares to unMineable over one outbound connection. |
| Privacy | Fair | XMRig is open source. The pool’s published policy covers mining records, monitoring, and site analytics. |
| Identity checks | Fair | Address-based mining is available. Payouts can require additional checks under the platform terms. |
| Support | Unknown | The support site lists a direct channel and Trustpilot shows public replies. We found too few current reports about actual ticket response times. |
| Earnings realism | Fair | Hashrate, electricity prices and unMineable's conversion rate vary. |
| Longevity | Unknown | The pool has published guides since 2022. Its platform terms name the brand without identifying a legal entity. |

**Cons**

- Unclaimed rewards can be forfeited after six months without a mining or referral reward. [Source](https://unmineable.com/support/article/term-and-conditions-platform-usage), checked 2026-12-03.
- unMineable reserves the right to change payout thresholds and other withdrawal limits. [Source](https://unmineable.com/support/article/term-and-conditions-platform-usage), checked 2026-12-03.
- The extra electricity can cost more than the coins earned. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/unmineable.md), checked 2026-11-26.
- Address stats, including the balance, are public to anyone who knows the address. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/unmineable.md), checked 2026-11-26.
- The privacy policy describes activity logs, analytics, and worker and reward records. [Source](https://unmineable.com/support/article/privacy-policy), checked 2026-12-03.
- An ordinary mining setup uses a payout address. The terms allow extra identity verification before payout. [Source](https://unmineable.com/support/article/term-and-conditions-platform-usage), checked 2026-12-03.
- unMineable’s terms leave container use unspecified. [Source](https://unmineable.com/support/article/term-and-conditions-platform-usage), checked 2026-12-03.

**Pros**

- The miner sends hashes to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-26.
- You can mine to a public address in the coin you choose without creating an account. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/unmineable.md), checked 2026-11-26.

<a id="wipter"></a>

### Wipter

**Grade F**, 6 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Wipter](guides/wipter.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The FAQ describes monthly payouts. Public reports did not establish a reliable timing pattern. |
| Payout terms | Poor | The terms describe requesting a payout once you reach the minimum. The FAQ describes automatic monthly payouts. |
| Account safety | Fair | Wipter can keep unpaid earnings when it terminates an account for suspected violations. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Wipter. Its FAQ says it accepts hosting connections. |
| Traffic transparency | Fair | Wipter describes uses such as website testing. Its terms leave customer checks unexplained. |
| Privacy | Fair | Wipter’s privacy policy lists account details, device information and location. |
| Identity checks | Unknown | Wipter’s terms describe account registration and a payout wallet. We could not verify whether extra checks apply at withdrawal. |
| Support | Unknown | Wipter lists a direct support channel. We found no pattern of response times in public reviews. |
| Earnings realism | Fair | Wipter now says earnings vary by location, demand and connection quality. |
| Longevity | Fair | ByteCrafted LLC operates Wipter. We found public coverage of the desktop service in 2024. |

**Cons**

- Wipter requires a $20 minimum and pays only in USDT on BNB Smart Chain. [Source](https://www.wipter.com/en/terms-and-conditions-of-use), checked 2026-12-03.
- Wipter forfeits unrequested earnings and earnings below the minimum when an account closes. [Source](https://www.wipter.com/en/terms-and-conditions-of-use), checked 2026-12-03.
- Wipter can terminate an account for suspected violations and keep its unpaid earnings. [Source](https://www.wipter.com/en/terms-and-conditions-of-use), checked 2026-12-03.
- Wipter lists uses such as website testing and gives no details on how it checks traffic buyers. [Source](https://wipter.com/en/support), checked 2026-12-03.
- Wipter’s app terms let it audit internet traffic. Its privacy policy lists location, device details and activity for its website. [Source](https://www.wipter.com/en/terms-and-conditions-of-use), checked 2026-12-03.
- Wipter says earnings depend on traffic, connection quality and location. Rates vary and earnings are not guaranteed. [Source](https://wipter.com/en/support), checked 2026-12-03.
- Wipter’s desktop sharing service was described as new in 2024. [Source](https://abcmine.club/about-wipter/), checked 2026-12-03.
- The terms name ByteCrafted LLC as Wipter’s operator. [Source](https://www.wipter.com/en/terms-and-conditions-of-use), checked 2026-12-03.
- Wipter’s terms leave container use unaddressed. [Source](https://www.wipter.com/en/terms-and-conditions-of-use), checked 2026-12-03.

**Pros**

- None found.

<a id="2miners-etc"></a>

### 2Miners ETC

**Grade F**, 5 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [2Miners ETC](guides/2miners-etc.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The ETC FAQ describes automatic payouts. We found too few specific, recent ETC receipt or failure reports to grade actual payouts. |
| Payout terms | Poor | The ETC pool applies a threshold. Its terms let it keep inactive miners’ unpaid rewards. |
| Account safety | Unknown | The pool terms cover inactive balances. Recent reviews did not show a repeated pattern of ETC miners blocked at cash-out with their rewards kept. |
| Fit with how CashPilotClub runs it | Fair | You run your own miner. The pool’s ETC setup guide supports rented hashpower. |
| Traffic transparency | Fair | The pool uses mining shares to find Ethereum Classic blocks and allocate block rewards. |
| Privacy | Fair | The privacy statement lists mining data, browser logs, and analytics services. |
| Identity checks | Good | The pool identifies miners and processes payouts by wallet address. |
| Support | Unknown | The terms list chat and the FAQ links to tickets. Recent public reports did not establish response times. |
| Earnings realism | Unknown | We checked the ETC FAQ and setup guide. We found no comparable measured earnings with a stated hashrate and electricity cost. |
| Longevity | Unknown | The pool’s About page and terms identify the 2Miners brand but do not name the legal entity that runs it. |

**Cons**

- The pool charges a 1% fee and holds payouts until your threshold is reached. [Source](https://etc.2miners.com/), checked 2026-11-25.
- The pool may keep unpaid rewards after 90 days without significant mining. [Source](https://2miners.com/terms), checked 2026-12-03.
- The pool explains how it turns submitted work into block rewards. It gives little detail on the checks applied to individual shares. [Source](https://etc.2miners.com/faq), checked 2026-12-03.
- The pool collects mining and browser activity. Its privacy policy allows third-party analytics. [Source](https://2miners.com/privacy), checked 2026-12-03.
- The pool terms do not address running mining software in a container. [Source](https://2miners.com/terms), checked 2026-12-03.

**Pros**

- Mining and payouts use a wallet address. The pool requires no registration, phone number, or identity document. [Source](https://2miners.com/privacy), checked 2026-12-03.

<a id="dawn"></a>

### Dawn Internet

**Grade F**, 5 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Dawn Internet](guides/dawn.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Dawn's validator documentation and rewards terms do not establish that validator points have been paid out. |
| Payout terms | Poor | Validator rewards are points with no guaranteed redemption. |
| Account safety | Fair | We did not establish a pattern of account closures with rewards withheld. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Dawn. Use the browser extension. |
| Traffic transparency | Fair | Dawn says the extension tests its network operators' connectivity. It does not explain how it screens those operators. |
| Privacy | Fair | Dawn's privacy policy lists device, logging and network usage data. |
| Identity checks | Unknown | Dawn's general terms describe feature-specific verification. We did not find a published validator cash-out process to check. |
| Support | Unknown | The Chrome Web Store listing and public reviews did not establish how often Dawn answers tickets. |
| Earnings realism | Poor | Validator points have no settled monetary value. |
| Longevity | Fair | Dawn launched the validator extension in August 2024, less than three years ago. |

**Cons**

- Dawn's terms give validator points no guaranteed path to redemption or a token distribution. [Source](https://infrastructure.finance/terms), checked 2026-12-03.
- Dawn's validator points have no settled monetary value. [Source](https://infrastructure.finance/terms), checked 2026-12-03.
- Dawn can end rewards participation without settling what is outstanding if it considers the user's conduct inappropriate. [Source](https://infrastructure.finance/terms), checked 2026-12-03.
- Dawn says the extension tests its network operators' connectivity. It does not explain how it screens those operators. [Source](https://infrastructure.finance/blog-posts/introducing-the-dawn-validator-extension), checked 2026-12-03.
- Dawn's extension handles identifying information, authentication data and location. Checked 2026-12-03.
- Dawn's privacy policy lists device, logging and network usage data. [Source](https://infrastructure.finance/privacy), checked 2026-12-03.
- Dawn launched the validator extension in August 2024, less than three years ago. [Source](https://infrastructure.finance/blog-posts/introducing-the-dawn-validator-extension), checked 2026-12-03.
- Dawn's terms do not address running the extension on a server or in a container. [Source](https://infrastructure.finance/terms), checked 2026-12-03.

**Pros**

- The extension's developer is Andrena, Inc. Checked 2026-12-03.

<a id="deeper-network"></a>

### Deeper Network

**Grade F**, 5 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Deeper Network](guides/deeper-network.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The hardware wallet documentation describes daily DPR deposits. We did not find first-hand evidence or a repeated user pattern of deposits arriving as expected. |
| Payout terms | Fair | Deeper Connect earns DPR tokens. Converting them to cash requires an exchange. |
| Account safety | Unknown | The device terms permit account closure. We did not find what happens to unpaid rewards or a repeated pattern of cash-out bans. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Deeper Network. Use a Deeper Connect device. |
| Traffic transparency | Fair | Deeper Network says other users can use your connection. The terms do not explain how those users are screened. |
| Privacy | Unknown | The device terms and security FAQ describe no central traffic logs and separate local logs. We did not confirm exactly what the mining client sends. |
| Identity checks | Unknown | The wallet documentation explains DPR transfers. It does not establish what identity checks are required for hardware mining or first cash-out. |
| Support | Unknown | Trustpilot reviews describe both helpful support and unanswered requests. We did not establish a current pattern of unanswered tickets. |
| Earnings realism | Poor | Paid in DPR, tied to a slow-growing credit score |
| Longevity | Good | Deeper Network continued to report work on its hardware and rewards in late 2026. |

**Cons**

- Mining rewards are in DPR and depend on a credit score that grows slowly or by staking DPR. [Source](https://deeper-network-inc.gitbook.io/deeper-connect-knowledge-base/faq/mining), checked 2026-11-04.
- Deeper Connect earns DPR tokens. Converting them to cash requires an exchange. [Source](https://deeper-network-inc.gitbook.io/deeper-connect-knowledge-base/faq/atomos/bandwidth-sharing), checked 2026-12-03.
- Deeper Network says other users can use your connection. The terms do not explain how those users are screened. [Source](https://shop.deeper.network/pages/terms-of-service), checked 2026-12-03.
- Deeper Network's device terms do not address running its mining software on a server or in a container. [Source](https://shop.deeper.network/pages/terms-of-service), checked 2026-12-03.

**Pros**

- Deeper Network Inc. was founded in 2018 and released the Deeper Connect Lite in 2019. [Source](https://deeper.io/pages/aboutus), checked 2026-12-03.
- Deeper Network continued to report work on its hardware and rewards in late 2026. [Source](https://shop.deeper.network/blogs/newsletters/deeper-network-bi-monthly-newsletter-2026-9-01-2026-10-31), checked 2026-12-03.

<a id="passiveapp"></a>

### PassiveApp

**Grade F**, 5 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [PassiveApp](guides/passiveapp.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked the payout terms and searched for independent reports. We found no consistent account of payouts arriving. |
| Payout terms | Poor | The terms set a $5 withdrawal minimum. The home page advertises a $3 minimum. |
| Account safety | Fair | Passive App can cancel accrued earnings if it suspends or closes an account over information it considers inaccurate, outdated or incomplete. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run PassiveApp. Use the provider’s app. |
| Traffic transparency | Fair | Passive App lists price monitoring and market research as customer uses. It says it vets companies and gives no details about the checks. |
| Privacy | Fair | PassiveApp collects device details, approximate location, payout information and app analytics. |
| Identity checks | Fair | Passive App and its payment processors may ask for personal information or documents before releasing a payout. |
| Support | Unknown | We found a contact form and a Discord channel but could not verify response times. |
| Earnings realism | Unknown | The provider says traffic demand varies by location. We found no measurements from a home connection. |
| Longevity | Poor | The provider lists only Windows as released on its download page. |

**Cons**

- The terms allow Passive App to cancel accrued earnings over inaccurate, outdated or incomplete account information. [Source](https://www.passiveapp.com/terms-of-use), checked 2026-12-03.
- The terms identify the operator only by its domain name, with no company name. [Source](https://www.passiveapp.com/terms-of-use), checked 2026-12-03.
- Passive App can cancel accrued earnings if it suspends or closes an account over information it considers inaccurate, outdated or incomplete. [Source](https://www.passiveapp.com/terms-of-use), checked 2026-12-03.
- Passive App lists price monitoring and market research as customer uses. It says it vets companies and gives no details about the checks. Checked 2026-12-03.
- PassiveApp collects device details, approximate location, payout information and app analytics. [Source](https://www.passiveapp.com/privacy-policy), checked 2026-12-03.
- Passive App and its payment processors may ask for personal information or documents before releasing a payout. [Source](https://www.passiveapp.com/terms-of-use), checked 2026-12-03.
- The terms require a device you own and give no guidance on servers or containers. [Source](https://www.passiveapp.com/terms-of-use), checked 2026-12-03.

**Pros**

- PassiveApp's site lists PayPal, crypto and gift cards from a $3 minimum. Checked 2026-11-04.

<a id="supportxmr"></a>

### SupportXMR

**Grade F**, 5 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [SupportXMR](guides/supportxmr.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The help page describes payouts and the pool lists payment activity. We found no repeated reports of completed or failed requests that could establish a current track record. |
| Payout terms | Fair | Monero only, a 0.6% pool fee, and 0.1 XMR before an automatic payout (0.01 XMR on request, for a 0.001 XMR fee). |
| Account safety | Unknown | The pool matches work to a payout address. We found neither written balance-hold terms nor a repeated pattern of confiscation. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub tracks the pool balance. You run the miner yourself. |
| Traffic transparency | Fair | The pool uses miners’ work to mine Monero and allocates resulting payouts to contributors. |
| Privacy | Unknown | The operator publishes the dashboard source. We found no policy on logging or retention that covers the live pool. |
| Identity checks | Good | The setup uses the payout address as the mining username. |
| Support | Unknown | The help page lists a direct operator address and a chat channel. We found no dependable record of response times. |
| Earnings realism | Unknown | The site shows hashrate and projected rewards. We found no comparison with actual earnings at the same hashrate. |
| Longevity | Unknown | The project’s public dashboard source dates to 2019. We did not verify a named legal operator for the live pool. |

**Cons**

- Paid in Monero only, with a 0.6% pool fee and a 0.1 XMR default threshold before an automatic payout. [Source](https://www.supportxmr.com/script_min.js), checked 2026-11-25.
- SupportXMR describes how it groups work for rewards. Its help page does not explain in detail how the pool validates submitted work. [Source](https://www.supportxmr.com/script_min.js), checked 2026-12-03.
- We could not find SupportXMR terms that address servers or containers. [Source](https://www.supportxmr.com/), checked 2026-12-03.

**Pros**

- SupportXMR’s setup asks for a Monero payout address as the mining username. [Source](https://www.supportxmr.com/script_min.js), checked 2026-12-03.

<a id="teneo"></a>

### Teneo Protocol

**Grade F**, 5 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Teneo Protocol](guides/teneo.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Teneo describes seasonal prizes. We found too few independent payout reports to assess payment timing. |
| Payout terms | Poor | USDC only as seasonal draw prizes; points become non-transferable $AGENTIC |
| Account safety | Unknown | The terms allow Teneo to suspend access. We found no terms or recurring reports about whether confirmed prizes are kept after suspension. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run Teneo. Use the Beacon app or the Beacon CLI. |
| Traffic transparency | Fair | Vetted business customers, vetting not described |
| Privacy | Fair | Teneo describes collecting connection and device data, including metadata from jobs run by the background browser. |
| Identity checks | Unknown | The Beacon page documents a wallet for prizes. We did not verify what personal information each winner must provide. |
| Support | Fair | The Beacon help page sends operators to Discord and the FAQ. |
| Earnings realism | Poor | No $TENEO launch date confirmed, Q2 2026 target passed |
| Longevity | Fair | Teneo introduced Beacon in June 2026 as the successor to its original browser-extension Community Node. |

**Cons**

- The Beacon's Fragments pay USDC only as prizes in seasonal draws, so running it does not earn a set amount. Checked 2026-11-27.
- Teneo says points will be consolidated into $AGENTIC, a non-transferable reward token, not the $TENEO token. Checked 2026-11-04.
- No $TENEO launch date, allocation or claim process had been confirmed by November 2026, after an earlier target of the second quarter of 2026 passed. [Source](https://blog.mexc.com/crypto-knowledge/teneo-airdrop-guide/), checked 2026-11-04.
- Teneo says the traffic comes from vetted business customers and blocks private addresses and abuse-prone ports, but does not say how it vets those customers. [Source](https://teneo-protocol.ai/blog/live-web-data-for-ai-agents), checked 2026-11-27.
- Teneo describes collecting connection and device data, including metadata from jobs run by the background browser. [Source](https://legal.teneo.pro/privacy), checked 2026-12-03.
- The ELOOP Foundation operates Teneo Beacon. [Source](https://legal.teneo.pro/terms), checked 2026-12-03.
- Teneo introduced Beacon in June 2026 as the successor to its original browser-extension Community Node. [Source](https://teneo-protocol.ai/blog/from-community-node-1-to-community-node-2-beacon), checked 2026-12-03.
- The Beacon help page sends operators to Discord and the FAQ. Checked 2026-12-03.
- Only one Beacon earns per internet connection. Teneo limits which datacenter hosting providers can earn and pays those at half the Fragment rate. Checked 2026-12-03.

**Pros**

- None found.

<a id="uprock"></a>

### Uprock

**Grade F**, 5 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Uprock](guides/uprock.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked UpRock’s withdrawal guide and public reports. We found no consistent evidence of current payout timing. |
| Payout terms | Fair | UPT tokens to a Solana wallet only, 250 UPT minimum |
| Account safety | Unknown | UpRock describes when it can suspend accounts. We could not verify what happens to unpaid earnings after a ban. |
| Fit with how CashPilotClub runs it | Poor | CashPilotClub does not run UpRock’s residential app. UpRock also offers a separate headless client for servers. |
| Traffic transparency | Good | UpRock names business customers and tells them how it checks some requests. |
| Privacy | Fair | The privacy policy lists activity logs, device details and location. |
| Identity checks | Unknown | The withdrawal guide describes a wallet, authenticator and confirmation code. It gives no general policy on document checks. |
| Support | Unknown | We checked the help centre and app reviews. We found no pattern of response times. |
| Earnings realism | Fair | The base rate depends on geography and connection quality. The UPT token is traded. |
| Longevity | Unknown | UpRock names Desert Core SRL in its terms. We could verify the token’s 2024 launch but not when that company began running the app. |

**Cons**

- UpRock bars servers and virtual machines from earning the app’s residential base rate. [Source](https://help.uprock.com/en/articles/5220025-how-to-increase-earn-rateupt-earned), checked 2026-12-03.
- UpRock's help centre says withdrawals are UPT tokens to a Solana wallet, with a 250 UPT minimum. [Source](https://help.uprock.com/en/articles/2057635-security-and-user-asset-protection-2fa-and-withdrawals), checked 2026-11-06.
- UpRock’s privacy policy covers usage logs, device identifiers and precise location depending on settings. [Source](https://uprock.ai/privacy-policy), checked 2026-12-03.
- UpRock says the app’s base rate can be low and varies with the device’s location and connection. [Source](https://help.uprock.com/en/articles/5220025-how-to-increase-earn-rateupt-earned), checked 2026-12-03.

**Pros**

- UpRock identifies business customers that use spare bandwidth for monitoring and web data collection. [Source](https://help.uprock.com/en/articles/5220025-how-to-increase-earn-rateupt-earned), checked 2026-12-03.
- UpRock says it can verify customers and ask them to prove their right to scrape data. [Source](https://uprock.ai/terms-of-use), checked 2026-12-03.
- UpRock’s acceptable use policy bars abusive traffic and lists uses it can investigate. [Source](https://uprock.ai/acceptable-use-policy), checked 2026-12-03.

<a id="blockcast"></a>

### Blockcast (BEACON)

**Grade F**, 4 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Blockcast (BEACON)](guides/blockcast.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The BEACON guide still lists rewards as coming soon. We found no verified cash-out record. |
| Payout terms | Poor | The BEACON documentation does not list methods or a redemption schedule. |
| Account safety | Unknown | We looked for BEACON terms and reports of bans or withheld rewards. We found no clear policy or matching reports. |
| Fit with how CashPilotClub runs it | Good | Set up Blockcast’s official Compose stack separately. It mounts the host Docker socket. |
| Traffic transparency | Fair | BEACON monitors network performance and verifies delivery metrics. |
| Privacy | Unknown | The BEACON FAQ describes coarse location collection. We could not verify the node’s full data collection and retention. |
| Identity checks | Unknown | We checked the node registration and rewards documentation. Registration details are published, but requirements for future reward redemptions remain unclear. |
| Support | Unknown | The provider lists Discord and a direct support address. We found too little evidence about how its support tickets are answered. |
| Earnings realism | Poor | The BEACON documentation lists rewards as coming soon. |
| Longevity | Fair | Blockcast’s BEACON container repository dates to March 2025. |

**Cons**

- The BEACON documentation lists rewards as coming soon and gives no cash-out method or schedule. [Source](https://docs.blockcast.network/main/getting-started/how-do-i-participate-in-the-network/beacon), checked 2026-12-03.
- Blockcast’s BEACON documentation gives no monetary value for its rewards. [Source](https://docs.blockcast.network/main/getting-started/how-do-i-participate-in-the-network/beacon), checked 2026-12-03.
- Blockcast describes delivery for streaming and gaming services. Its participation guide does not explain how those customers are screened. [Source](https://docs.blockcast.network/main/getting-started/how-do-i-participate-in-the-network), checked 2026-12-03.
- Blockcast’s BEACON container repository dates to March 2025. [Source](https://api.github.com/repos/Blockcast/beacon-docker-compose), checked 2026-12-03.

**Pros**

- Blockcast publishes a Docker image and a Compose file for its BEACON node. [Source](https://docs.blockcast.network/main/getting-started/how-do-i-participate-in-the-network/beacon), checked 2026-12-03.

<a id="bytebenefit"></a>

### Bytebenefit

**Grade F**, 4 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Bytebenefit](guides/bytebenefit.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found earlier reports of successful payouts and two newer reports of payout-page errors. The newer reports fall below our threshold for a recurring problem. |
| Payout terms | Unknown | ByteBenefit advertises PayPal and cryptocurrency withdrawals from 3 Coins. Check the account dashboard for current options and thresholds. We could not verify current fees or the terms for earned funds. |
| Account safety | Unknown | No reports either way. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run ByteBenefit. You install its own app. |
| Traffic transparency | Good | ByteBenefit says its bandwidth goes to Infatica’s web-intelligence clients. |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy. |
| Identity checks | Unknown | Not documented on pages we read. |
| Support | Unknown | One Trustpilot reviewer says ByteBenefit support did not reply and Infatica's support sent them back to it; one is not a pattern. |
| Earnings realism | Unknown | ByteBenefit publishes a per-GB rate. We found too little measured home earnings data to check it. |
| Longevity | Fair | ByteBenefit names Saler Pte. Ltd. The Android app appeared in November 2024 and left Google Play in April 2026. |

**Cons**

- The Android app left Google Play in April 2026 after 17 months. [Source](https://www.appbrain.com/app/bytebenefit/io.bytebenefit.app), checked 2026-11-04.
- We could not verify ByteBenefit’s terms for servers or containers. [Source](https://bytebenefit.io/terms-of-use), checked 2026-12-03.

**Pros**

- ByteBenefit lists a minimum payout of 3 Coins. [Source](https://bytebenefit.io/payouts), checked 2026-12-03.
- Infatica checks its proxy buyers’ identities and business use before granting access. [Source](https://infatica.io/trust-center/), checked 2026-12-03.
- Infatica names permitted uses including market research and brand protection. Its published rules bar fraud and unauthorized access. [Source](https://infatica.io/trust-center/), checked 2026-12-03.
- ByteBenefit names Saler Pte. Ltd. as its operator. [Source](https://bytebenefit.io/help), checked 2026-12-03.

<a id="ionet"></a>

### io.net

**Grade F**, 4 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [io.net](guides/ionet.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The rewards guide describes withdrawals. We found too few matching reports to verify whether suppliers are paid on time. |
| Payout terms | Fair | Paid in IO token, payout model changed in 2026 |
| Account safety | Unknown | The support centre lists reasons workers can be blocked. We did not verify how blocks affect rewards already earned. |
| Fit with how CashPilotClub runs it | Fair | CashPilotClub does not run io.net. Operators install the IO Worker launcher. |
| Traffic transparency | Fair | io.net describes customers and workloads. We found no published explanation of how it checks customers. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | io.net lists the wallet requirements. We did not verify which identity checks apply to worker payouts. |
| Support | Unknown | io.net accepts worker support tickets. We did not find enough reports to verify response times. |
| Earnings realism | Poor | Rewards came from emissions, GPUs sit idle most of the time |
| Longevity | Fair | About 1.8 million fake GPUs in April 2024, CEO stepped down |

**Cons**

- Supplier rewards were paid from token emissions regardless of paid jobs, and GPU owners report sitting idle most of the time. [Source](https://ownyourmind.ai/projects/io-net/), checked 2026-11-04.
- Rewards are in the IO token and the payout model changed in 2026 to a dollar-pegged engine. [Source](https://ownyourmind.ai/projects/io-net/), checked 2026-11-04.
- In April 2024 about 1.8 million fake GPUs tried to join through a leaked authentication token, and the CEO later stepped down before the token launch. [Source](https://www.theblock.co/news/defi/2024-04-28-solana-based-depin-io-net-ceo-claims-network-was-attacked-in-detailed-postmortem-291315), checked 2026-11-04.
- io.net says customers run AI and machine-learning workloads. We found no description of how it screens customers. [Source](https://io.net/docs/guides/faq), checked 2026-12-03.
- io.net requires its containers to run separately from other Docker projects. [Source](https://support.io.net/en/support/solutions/articles/156000093905-io-worker-automatically-deleting-docker-containers), checked 2026-12-03.

**Pros**

- None found.

<a id="spide"></a>

### Spide

**Grade F**, 4 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Spide](guides/spide.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We checked Spide’s terms and Trustpilot. We found no confirmed payout and no pattern of missing payments. |
| Payout terms | Poor | The terms let Spide cancel earned funds. Its published payout methods differ between pages. |
| Account safety | Fair | The terms allow account closure and loss of earnings for disputed account details. |
| Fit with how CashPilotClub runs it | Poor | CashPilotClub does not run Spide. You use Spide’s own app. |
| Traffic transparency | Fair | The terms describe buyer uses such as market research and brand protection. We found no details on screening. |
| Privacy | Fair | Spide’s privacy policy lists device, location, and usage data. |
| Identity checks | Fair | Cash-out checks vary by payment method. |
| Support | Unknown | We checked public reviews and found too little evidence of how Spide handles support requests. |
| Earnings realism | Unknown | Spide shows an earnings calculator. We found too little measured or reported earnings data to assess it. |
| Longevity | Poor | Spide publishes a brand name and legal jurisdiction but no named legal entity. |

**Cons**

- Spide can cancel accrued earnings if it believes account details are inaccurate or incomplete. [Source](https://www.spide.network/terms-of-use.html), checked 2026-12-03.
- The terms identify the operator only by its domain name, with no company name. [Source](https://www.spide.network/terms-of-use.html), checked 2026-12-03.
- Spide’s terms prohibit using its app on servers or with VPNs or proxies. [Source](https://www.spide.network/terms-of-use.html), checked 2026-12-03.
- Spide can close an account and cancel accrued earnings if it believes the account details are inaccurate or incomplete. [Source](https://www.spide.network/terms-of-use.html), checked 2026-12-03.
- Spide names uses such as market research and brand protection. Its terms do not explain how it vets those buyers. [Source](https://www.spide.network/terms-of-use.html), checked 2026-12-03.
- Spide collects your device model, approximate location, charging state, and app usage analytics. [Source](https://www.spide.network/privacy-policy.html), checked 2026-12-03.
- Spide and its payment processors can ask for more personal information when you cash out. [Source](https://www.spide.network/terms-of-use.html), checked 2026-12-03.

**Pros**

- None found.

<!-- END GENERATED: ratings -->
