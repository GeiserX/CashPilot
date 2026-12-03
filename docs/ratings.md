# Provider ratings

Every provider CashPilot can run or track gets a letter grade. The grade comes from the same ten questions, asked of every provider the same way, and each answer rests on a source you can open: the provider's own terms or help pages, its replies to users, a repeated pattern in user reports, or what happened when we ran it and cashed out.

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

## Disputing a grade

If a con is wrong or out of date, open an issue at https://github.com/GeiserX/CashPilot/issues with a source that shows it. A grade changes only when a verdict changes, and a verdict changes only on evidence. That applies to providers too.

<!-- BEGIN GENERATED: ratings -->

## The criteria

| Criterion | The question | Good | Fair | Poor |
|---|---|---|---|---|
| Payout record | Do payouts arrive, and on time? | Payouts arrive, shown by our own payout or by many matching user reports, and reports of late or missing ones are rare. | Payouts arrive, but there is a repeated pattern of delays or of payouts held for review. | Repeated, specific reports of payouts that never arrived, or the provider stopped paying. |
| Payout terms | How high is the minimum, which methods are there, what are the fees, and does a balance expire? | A low minimum, a common method such as PayPal or bank transfer, small fees and no expiry. | One of these is a real obstacle, such as a high minimum, crypto only, a large fee or an expiring balance. | Several of them at once, or terms that let the provider keep a balance you earned. |
| Account safety | Do accounts get banned, and is the balance confiscated, especially at cash-out? | Bans are rare and follow a stated rule; a banned account keeps or is paid its balance. | The terms let the provider keep the balance of a banned account, but there is no repeated pattern of it. | A repeated pattern of accounts banned at or near cash-out with the balance kept. |
| Fit with how CashPilot runs it | Do the terms allow running it the way CashPilot does, in a container on a home server? | Containers or servers are allowed, or the official client is a container image. | The terms are silent on containers, or allow them with conditions such as one device per IP, or CashPilot does not run the provider at all (it is an app, extension or device you set up yourself), so the question does not apply. | The terms forbid containers, virtual machines or servers. |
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

- **Capped at B.** The provider forbids running its software in a container, so CashPilot has to run it another way. That caps the grade at B.
- **Capped at D.** A poor payout record or poor account safety caps the grade at D, because getting paid is the point.
- **Capped at C.** Four or more criteria could not be checked, so the grade is capped at C for thin evidence.

What a cited con or pro may rest on:

- `terms`: The provider's own terms, help centre or documentation.
- `provider_reply`: The provider's own reply to a user, for example on a review site.
- `our_experience`: What happened when we ran it or cashed out, written up in this repo.
- `user_reports`: A pattern in user reports, never a single complaint. At least three reviewers or posters describing the same specific problem, or two backed by an independent second source. An aggregate summary written by the review site counts as one source.
- `press`: A news article, a court record or a public filing.

## All providers

<div class="ratings-summary" markdown>

| Provider | Grade | Score | Unchecked | Worst con | Reviewed |
|---|:---:|:---:|:---:|---|---|
| <a href="#sia-hostd">Sia (hostd)</a> | C | 12 of 20 | 2 | <span class="ratings-con" title="Earnings are Siacoin in your own wallet: there is no payout to a bank, so you sell on an exchange yourself.">Earnings are Siacoin in your own wallet: there is no payout to a bank, so you sell on an exchange yourself.</span> | 2026-11-04 |
| <a href="#swarm-bee">Swarm (Bee)</a> | C | 12 of 20 | 2 | <span class="ratings-con" title="Requires a non-refundable 10 xBZZ stake plus xDAI gas on Gnosis Chain, and pays in xBZZ only.">Requires a non-refundable 10 xBZZ stake plus xDAI gas on Gnosis Chain, and pays in xBZZ only.</span> | 2026-11-30 |
| <a href="#mysterium">MystNodes</a> | D | 10 of 20 | 4 | <span class="ratings-con" title="About 21% of every settlement goes in fees, the 20% Hermes fee plus a transaction fee, and earnings are paid in the MYST token.">About 21% of every settlement goes in fees, the 20% Hermes fee plus a transaction fee, and earnings are paid in the MYST token.</span> | 2026-11-04 |
| <a href="#packetstream">PacketStream</a> | D | 10 of 20 | 2 | <span class="ratings-con" title="Trustpilot reviewers in 2025 and 2026 report payouts arriving late or not at all, and one long-time user says payouts slowed and then stopped; others in 2026 report being paid.">Trustpilot reviewers in 2025 and 2026 report payouts arriving late or not at all, and one long-time user says payouts slowed and then stopped; others in 2026 report being paid.</span> | 2026-11-04 |
| <a href="#onocoy">onocoy</a> | D | 9 of 20 | 3 | <span class="ratings-con" title="Station rewards are claimed as ONO through a connected Solana wallet.">Station rewards are claimed as ONO through a connected Solana wallet.</span> | 2026-11-30 |
| <a href="#proxybase">ProxyBase</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="ProxyBase itself wrote in August 2025 that it is new and not yet the place to maximise earnings.">ProxyBase itself wrote in August 2025 that it is new and not yet the place to maximise earnings.</span> | 2026-11-04 |
| <a href="#storj">Storj</a> | D | 9 of 20 | 3 | <span class="ratings-con" title="CoinDesk reported on 27 July 2026 that Storj Labs had filed for Chapter 11 bankruptcy protection.">CoinDesk reported on 27 July 2026 that Storj Labs had filed for Chapter 11 bankruptcy protection.</span> | 2026-11-04 |
| <a href="#xmrig">XMRig (Monero CPU mining)</a> | D | 9 of 20 | 4 | <span class="ratings-con" title="A payout requires enough XMR to meet your pool threshold.">A payout requires enough XMR to meet your pool threshold.</span> | 2026-11-25 |
| <a href="#honeygain">Honeygain</a> | D | 8 of 20 | 3 | <span class="ratings-con" title="The terms let Honeygain write off earnings that reached the $20 threshold and were not paid out within 24 months, and treat earnings as expired after six months without use.">The terms let Honeygain write off earnings that reached the $20 threshold and were not paid out within 24 months, and treat earnings as expired after six months without use.</span> | 2026-11-04 |
| <a href="#idlepay">IdlePay</a> | D | 8 of 20 | 3 | <span class="ratings-con" title="Payouts are in USDT only, from $10, and each request is reviewed and sent by hand. After a new payout address is confirmed, every withdrawal pauses for 48 hours.">Payouts are in USDT only, from $10, and each request is reviewed and sent by hand. After a new payout address is confirmed, every withdrawal pauses for 48 hours.</span> | 2026-11-28 |
| <a href="#srbminer-multi">SRBMiner-Multi (GPU mining)</a> | D | 8 of 20 | 4 | <span class="ratings-con" title="The miner keeps 2% of hashing time on Pearl and 0.85% on Zano and Ravencoin.">The miner keeps 2% of hashing time on Pearl and 0.85% on Zano and Ravencoin.</span> | 2026-11-26 |
| <a href="#unmineable">unMineable (CPU mining, paid in your coin)</a> | D | 8 of 20 | 4 | <span class="ratings-con" title="unMineable keeps a 0.75% platform fee with the referral code and pays only from each coin&#x27;s threshold.">unMineable keeps a 0.75% platform fee with the referral code and pays only from each coin's threshold.</span> | 2026-11-26 |
| <a href="#earnapp">EarnApp</a> | D | 7 of 20 | 5 | <span class="ratings-con" title="EarnApp&#x27;s help centre says installing it in Docker containers, virtual machines, hosting services or home servers is strictly prohibited, which is how CashPilot runs it.">EarnApp's help centre says installing it in Docker containers, virtual machines, hosting services or home servers is strictly prohibited, which is how CashPilot runs it.</span> | 2026-11-04 |
| <a href="#golem">Golem Network</a> | D | 7 of 20 | 6 | <span class="ratings-con" title="CashPilot does not run Golem: you install the provider agent yourself, so CashPilot cannot deploy or update it for you. Golem documents running the provider in its own Docker image.">CashPilot does not run Golem: you install the provider agent yourself, so CashPilot cannot deploy or update it for you. Golem documents running the provider in its own Docker image.</span> | 2026-11-04 |
| <a href="#kryptex-xmr">Kryptex Pool (Monero)</a> | D | 7 of 20 | 5 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-11-30 |
| <a href="#kryptex-quai">Kryptex Pool (Quai)</a> | D | 7 of 20 | 5 | <span class="ratings-con" title="Kryptex does not convert Quai to Bitcoin yet, so you need a Quai wallet.">Kryptex does not convert Quai to Bitcoin yet, so you need a Quai wallet.</span> | 2026-11-29 |
| <a href="#noderr">Noderr Micronodes</a> | D | 7 of 20 | 3 | <span class="ratings-con" title="Rewards are testnet NODR with no market value. The published cap is 0.1 NODR an hour and 2.4 NODR a day per wallet, paid in batches.">Rewards are testnet NODR with no market value. The published cap is 0.1 NODR an hour and 2.4 NODR a day per wallet, paid in batches.</span> | 2026-12-02 |
| <a href="#urnetwork">URnetwork</a> | D | 7 of 20 | 4 | <span class="ratings-con" title="Unclaimed epochs expire, and the old USDC payouts were cancelled for networks with no wallet linked within 30 days.">Unclaimed epochs expire, and the old USDC payouts were cancelled for networks with no wallet linked within 30 days.</span> | 2026-11-04 |
| <a href="#anyone-protocol">Anyone Protocol</a> | F | 6 of 20 | 5 | <span class="ratings-con" title="A relay earns nothing unless 100 ANYONE is locked for it for at least 180 days, and each reward claim is signed in your wallet.">A relay earns nothing unless 100 ANYONE is locked for it for at least 180 days, and each reward claim is signed in your wallet.</span> | 2026-11-04 |
| <a href="#bytelixir">Bytelixir</a> | F | 6 of 20 | 6 | <span class="ratings-con" title="Crypto only, and the minimum depends on the coin, from $5 for USDT to $250 for Bitcoin.">Crypto only, and the minimum depends on the coin, from $5 for USDT to $250 for Bitcoin.</span> | 2026-11-04 |
| <a href="#clore-ai">Clore.ai</a> | F | 6 of 20 | 3 | <span class="ratings-con" title="Neither the terms nor the privacy policy name a legal entity, and the terms leave the governing jurisdiction to a later version.">Neither the terms nor the privacy policy name a legal entity, and the terms leave the governing jurisdiction to a later version.</span> | 2026-11-27 |
| <a href="#kryptex-ergo">Kryptex Pool (Ergo)</a> | F | 6 of 20 | 5 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-11-29 |
| <a href="#kryptex-pearl">Kryptex Pool (Pearl)</a> | F | 6 of 20 | 6 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-11-25 |
| <a href="#kryptex-quantus">Kryptex Pool (Quantus)</a> | F | 6 of 20 | 6 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-11-28 |
| <a href="#kryptex-ravencoin">Kryptex Pool (Ravencoin)</a> | F | 6 of 20 | 5 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-11-29 |
| <a href="#kryptex-xelis">Kryptex Pool (Xelis)</a> | F | 6 of 20 | 5 | <span class="ratings-con" title="Kryptex can suspend inactive accounts at six months and delete them at one year.">Kryptex can suspend inactive accounts at six months and delete them at one year.</span> | 2026-11-29 |
| <a href="#proxybase-xyz">ProxyBase Markets</a> | F | 6 of 20 | 6 | <span class="ratings-con" title="Payouts are USDC on Tempo Chain, to any EVM address whose key you hold.">Payouts are USDC on Tempo Chain, to any EVM address whose key you hold.</span> | 2026-11-04 |
| <a href="#repocket">Repocket</a> | F | 6 of 20 | 2 | <span class="ratings-con" title="Several Trustpilot reviewers report cancelled payouts and balances reset to zero; one says support cited irregular bandwidth earnings. The page rates Repocket 2.7 and notes it has not replied to negative reviews.">Several Trustpilot reviewers report cancelled payouts and balances reset to zero; one says support cited irregular bandwidth earnings. The page rates Repocket 2.7 and notes it has not replied to negative reviews.</span> | 2026-11-04 |
| <a href="#bitping">Bitping</a> | F | 5 of 20 | 7 | <span class="ratings-con" title="Withdrawals are paid in Solana (SOL), to an address you type into each request.">Withdrawals are paid in Solana (SOL), to an address you type into each request.</span> | 2026-11-04 |
| <a href="#earnfm">Earn.fm</a> | F | 5 of 20 | 6 | <span class="ratings-con" title="A $15 minimum, a $1 to $3 fee on USDT, and a bank wire only from $1,000.">A $15 minimum, a $1 to $3 fee on USDT, and a bank wire only from $1,000.</span> | 2026-11-04 |
| <a href="#ebesucher">Ebesucher</a> | F | 5 of 20 | 7 | <span class="ratings-con" title="CashPilot does not run eBesucher: it is a browser extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.">CashPilot does not run eBesucher: it is a browser extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.</span> | 2026-11-04 |
| <a href="#flux">Flux</a> | F | 5 of 20 | 6 | <span class="ratings-con" title="The smallest node tier needs 1,000 FLUX locked as collateral.">The smallest node tier needs 1,000 FLUX locked as collateral.</span> | 2026-11-04 |
| <a href="#iproyal">IPRoyal Pawns</a> | F | 5 of 20 | 4 | <span class="ratings-con" title="The terms say an account can be blocked without prior notice for abuse of withdrawal conditions or multiple accounts, and its earnings may then not be paid out.">The terms say an account can be blocked without prior notice for abuse of withdrawal conditions or multiple accounts, and its earnings may then not be paid out.</span> | 2026-11-04 |
| <a href="#sentinel-dvpn">Sentinel dVPN</a> | F | 5 of 20 | 6 | <span class="ratings-con" title="Payments are in the P2P token, and 20% of every bandwidth payment goes to stakers rather than the node host.">Payments are in the P2P token, and 20% of every bandwidth payment goes to stakers rather than the node host.</span> | 2026-11-04 |
| <a href="#traffmonetizer">Traffmonetizer</a> | F | 5 of 20 | 4 | <span class="ratings-con" title="Trustpilot rates it 1.9; reviewers from 2023 to November 2026 report payouts pending for weeks, or marked completed with no matching transaction.">Trustpilot rates it 1.9; reviewers from 2023 to November 2026 report payouts pending for weeks, or marked completed with no matching transaction.</span> | 2026-11-04 |
| <a href="#helium">Helium</a> | F | 4 of 20 | 6 | <span class="ratings-con" title="HIP 149 retired Proof-of-Coverage rewards on 6 July 2026; IoT hotspots now earn only for data they carry, and more than 114,000 of them carried none.">HIP 149 retired Proof-of-Coverage rewards on 6 July 2026; IoT hotspots now earn only for data they carry, and more than 114,000 of them carried none.</span> | 2026-11-04 |
| <a href="#ocean">OCEAN</a> | F | 4 of 20 | 7 | <span class="ratings-con" title="Paid in Bitcoin only, and nothing is paid on-chain until your balance reaches 0.01048576 BTC.">Paid in Bitcoin only, and nothing is paid on-chain until your balance reaches 0.01048576 BTC.</span> | 2026-11-25 |
| <a href="#proxylite">ProxyLite</a> | F | 4 of 20 | 7 | <span class="ratings-con" title="The site&#x27;s owner is hidden in its domain records, and we found no named company behind it.">The site's owner is hidden in its domain records, and we found no named company behind it.</span> | 2026-11-04 |
| <a href="#vast-ai">Vast.ai</a> | F | 4 of 20 | 7 | <span class="ratings-con" title="A host earns only while rented, and Vast&#x27;s own figures for a consumer GPU depend on rental type and reliability score.">A host earns only while rented, and Vast's own figures for a consumer GPU depend on rental type and reliability score.</span> | 2026-11-04 |
| <a href="#bytebenefit">Bytebenefit</a> | F | 3 of 20 | 7 | <span class="ratings-con" title="The app&#x27;s Google Play listing says your traffic serves web-intelligence requests by Infatica&#x27;s clients, without saying who they are or how they are checked.">The app's Google Play listing says your traffic serves web-intelligence requests by Infatica's clients, without saying who they are or how they are checked.</span> | 2026-11-04 |
| <a href="#grass">Grass</a> | F | 3 of 20 | 6 | <span class="ratings-con" title="Rewards come only through airdrop seasons. Long-running node operators reported season 2 estimates in the single to low double-digit dollar range.">Rewards come only through airdrop seasons. Long-running node operators reported season 2 estimates in the single to low double-digit dollar range.</span> | 2026-11-04 |
| <a href="#ionet">io.net</a> | F | 3 of 20 | 6 | <span class="ratings-con" title="Supplier rewards were paid from token emissions regardless of paid jobs, and GPU owners report sitting idle most of the time.">Supplier rewards were paid from token emissions regardless of paid jobs, and GPU owners report sitting idle most of the time.</span> | 2026-11-04 |
| <a href="#nosana">Nosana</a> | F | 3 of 20 | 7 | <span class="ratings-con" title="Each host must lock a NOS stake sized to its GPU&#x27;s hourly price.">Each host must lock a NOS stake sized to its GPU's hourly price.</span> | 2026-11-04 |
| <a href="#passiveapp">PassiveApp</a> | F | 3 of 20 | 8 | <span class="ratings-con" title="CashPilot does not run PassiveApp: you use the provider&#x27;s own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.">CashPilot does not run PassiveApp: you use the provider's own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.</span> | 2026-11-04 |
| <a href="#proxyrack">ProxyRack</a> | F | 3 of 20 | 8 | <span class="ratings-con" title="ProxyRack&#x27;s help centre says removing a device takes that device&#x27;s earnings off your account, and they come back only if the same device is added again.">ProxyRack's help centre says removing a device takes that device's earnings off your account, and they come back only if the same device is added again.</span> | 2026-11-04 |
| <a href="#salad">Salad</a> | F | 3 of 20 | 8 | <span class="ratings-con" title="CashPilot does not run Salad: you use the provider&#x27;s own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.">CashPilot does not run Salad: you use the provider's own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.</span> | 2026-11-04 |
| <a href="#blockcast">Blockcast (BEACON)</a> | F | 2 of 20 | 6 | <span class="ratings-con" title="Blockcast BEACON currently earns points only, with no launched token or cash payout schedule.">Blockcast BEACON currently earns points only, with no launched token or cash payout schedule.</span> | 2026-11-30 |
| <a href="#nodepay">Nodepay</a> | F | 2 of 20 | 7 | <span class="ratings-con" title="In its first season review Nodepay removed more than 300,000 accounts it judged to be bots and cancelled 17 billion points.">In its first season review Nodepay removed more than 300,000 accounts it judged to be bots and cancelled 17 billion points.</span> | 2026-11-04 |
| <a href="#supportxmr">SupportXMR</a> | F | 2 of 20 | 8 | <span class="ratings-con" title="Paid in Monero only, with a 0.6% pool fee and a 0.1 XMR default threshold before an automatic payout.">Paid in Monero only, with a 0.6% pool fee and a 0.1 XMR default threshold before an automatic payout.</span> | 2026-11-25 |
| <a href="#teneo">Teneo Protocol</a> | F | 2 of 20 | 6 | <span class="ratings-con" title="The Beacon&#x27;s Fragments pay USDC only as prizes in seasonal draws, so running it does not earn a set amount.">The Beacon's Fragments pay USDC only as prizes in seasonal draws, so running it does not earn a set amount.</span> | 2026-11-27 |
| <a href="#uprock">Uprock</a> | F | 2 of 20 | 7 | <span class="ratings-con" title="UpRock&#x27;s help centre says withdrawals are UPT tokens to a Solana wallet, with a 250 UPT minimum.">UpRock's help centre says withdrawals are UPT tokens to a Solana wallet, with a 250 UPT minimum.</span> | 2026-11-04 |
| <a href="#2miners-etc">2Miners ETC</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="The pool charges a 1% fee and holds payouts until your threshold is reached.">The pool charges a 1% fee and holds payouts until your threshold is reached.</span> | 2026-11-25 |
| <a href="#dawn">Dawn Internet</a> | F | 1 of 20 | 7 | <span class="ratings-con" title="The extension earns points; no token distribution to node operators had been confirmed by October 2026.">The extension earns points; no token distribution to node operators had been confirmed by October 2026.</span> | 2026-11-04 |
| <a href="#deeper-network">Deeper Network</a> | F | 1 of 20 | 8 | <span class="ratings-con" title="Mining rewards are in DPR and depend on a credit score that grows slowly or by staking DPR.">Mining rewards are in DPR and depend on a credit score that grows slowly or by staking DPR.</span> | 2026-11-04 |
| <a href="#herominers-kas">HeroMiners Kaspa</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="The pool charges a 0.9% fee and holds payouts until your threshold is reached.">The pool charges a 0.9% fee and holds payouts until your threshold is reached.</span> | 2026-11-25 |
| <a href="#kryptex-conflux">Kryptex Pool (Conflux)</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="You set up and run the miner outside CashPilot.">You set up and run the miner outside CashPilot.</span> | 2026-12-03 |
| <a href="#kryptex-nexa">Kryptex Pool (Nexa)</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="You set up and run the miner outside CashPilot.">You set up and run the miner outside CashPilot.</span> | 2026-12-03 |
| <a href="#kryptex-tari-cuckaroo29">Kryptex Pool (Tari Cuckaroo29)</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="You set up and run the miner outside CashPilot.">You set up and run the miner outside CashPilot.</span> | 2026-12-03 |
| <a href="#nodle">Nodle</a> | F | 1 of 20 | 8 | <span class="ratings-con" title="One reviewer reports about $3 earned over three to four years; others report daily earnings falling sharply.">One reviewer reports about $3 earned over three to four years; others report daily earnings falling sharply.</span> | 2026-11-04 |
| <a href="#spide">Spide</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="CashPilot does not run Spide: you use the provider&#x27;s own app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.">CashPilot does not run Spide: you use the provider's own app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.</span> | 2026-11-04 |
| <a href="#theta-edge">Theta Edge Node</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="CashPilot does not run Theta Edge: you use the provider&#x27;s own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.">CashPilot does not run Theta Edge: you use the provider's own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.</span> | 2026-11-04 |
| <a href="#titan">Titan Network</a> | F | 1 of 20 | 8 | <span class="ratings-con" title="Titan&#x27;s own help says a running node does not guarantee earnings: with no task assigned it earns nothing, and rewards are in the TNT token.">Titan's own help says a running node does not guarantee earnings: with no task assigned it earns nothing, and rewards are in the TNT token.</span> | 2026-11-04 |
| <a href="#wipter">Wipter</a> | F | 1 of 20 | 9 | <span class="ratings-con" title="CashPilot does not run Wipter: you use the provider&#x27;s own desktop or phone app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.">CashPilot does not run Wipter: you use the provider's own desktop or phone app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers.</span> | 2026-11-13 |
| <a href="#kryptex-tari-randomx">Kryptex Pool (Tari RandomX)</a> | F | 0 of 20 | 10 | <span class="ratings-con" title="None found">None found</span> | 2026-12-03 |

</div>

## Provider details

<a id="sia-hostd"></a>

### Sia (hostd)

**Grade C**, 12 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Sia (hostd)](guides/sia-hostd.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Payment is by on-chain contract; we have no host of our own to report. |
| Payout terms | Fair | Siacoin to your own wallet, you sell on an exchange |
| Account safety | Fair | Collateral burned if the host misses storage proofs |
| Fit with how CashPilot runs it | Good | Published as a container image by the Sia Foundation |
| Traffic transparency | Fair | Encrypted fragments, no IP routing, renters not described |
| Privacy | Good | Open-source hostd (MIT) |
| Identity checks | Good | Permissionless, no signup or account |
| Support | Unknown | No pattern found. |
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

<a id="swarm-bee"></a>

### Swarm (Bee)

**Grade C**, 12 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-11-30. Setup guide: [Swarm (Bee)](guides/swarm-bee.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Rewards are settled on Gnosis Chain; we have not run our own staking node to report payouts. |
| Payout terms | Fair | Pays xBZZ on Gnosis Chain; you swap and off-ramp yourself, and the 10 xBZZ stake is non-refundable. |
| Account safety | Fair | Permissionless protocol, but the 10 xBZZ stake is non-refundable and can be frozen/slashed on misbehavior. |
| Fit with how CashPilot runs it | Good | Ethereum Swarm publishes official multi-arch Docker images for Bee. |
| Traffic transparency | Fair | Encrypted chunk storage with no IP proxying, though uploaders are permissionless and unvetted. |
| Privacy | Good | Bee is open source under the BSD-3-Clause licence. |
| Identity checks | Good | Permissionless node; no signup, account, or KYC required. |
| Support | Unknown | Community channels exist; we have not tested response times. |
| Earnings realism | Fair | July 2026 average was 11.14 xBZZ per active staking node, under $1/month. |
| Longevity | Good | Ethereum Swarm has developed Bee in the open since 2020. |

**Cons**

- Requires a non-refundable 10 xBZZ stake plus xDAI gas on Gnosis Chain, and pays in xBZZ only. [Source](https://docs.ethswarm.org/docs/bee/working-with-bee/staking), checked 2026-11-30.
- The 10 xBZZ stake cannot be withdrawn once locked, and protocol violations can freeze or slash rewards. [Source](https://docs.ethswarm.org/docs/bee/working-with-bee/staking), checked 2026-11-30.
- Active staking nodes averaged 11.14 xBZZ per month in July 2026, under $1/month at observed prices. [Source](https://www.ethswarm.org/blog/2026/swarm-state-of-the-network-july-2026/), checked 2026-11-30.
- Uploaders on Swarm are permissionless; nodes store encrypted chunks without uploader vetting. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/swarm-bee.yml), checked 2026-11-30.

**Pros**

- Ethereum Swarm publishes official multi-arch Docker images (amd64, arm64, arm/v7) for Bee. [Source](https://hub.docker.com/r/ethersphere/bee), checked 2026-11-30.
- Bee is open source under the BSD-3-Clause licence. [Source](https://github.com/ethersphere/bee), checked 2026-11-30.
- Permissionless node with no signup, account, or identity checks. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/swarm-bee.yml), checked 2026-11-30.
- Developed in the open by the Swarm Foundation since 2020. [Source](https://github.com/ethersphere/bee), checked 2026-11-30.

<a id="mysterium"></a>

### MystNodes

**Grade D**, 10 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [MystNodes](guides/mysterium.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Settlements are on-chain and automatic; we have not published our own settlement history yet. |
| Payout terms | Fair | About 21% of each settlement goes in fees, paid in MYST |
| Account safety | Unknown | Settled earnings sit in a wallet you own, but we found no stated ban rule and no reports either way. |
| Fit with how CashPilot runs it | Good | Own Docker image, mysteriumnetwork/myst |
| Traffic transparency | Fair | Exit for VPN, proxy and scraping customers, no choice |
| Privacy | Good | Open-source node software (GPL-3.0) |
| Identity checks | Good | Paid to your own wallet, no phone or ID needed |
| Support | Unknown | Trustpilot has 16 reviews and none in the last year; not enough to judge. |
| Earnings realism | Unknown | Not measured against a provider figure. |
| Longevity | Good | Developed by Blockdev AG in Zug, node project running since 2017 |

**Cons**

- About 21% of every settlement goes in fees, the 20% Hermes fee plus a transaction fee, and earnings are paid in the MYST token. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/mysterium.yml), checked 2026-11-04.
- Your node is an exit for Mysterium's VPN, proxy and data-scraping customers, and you cannot choose which of them it carries. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/mysterium.yml), checked 2026-11-04.

**Pros**

- The node software is open source under the GPL-3.0. [Source](https://github.com/mysteriumnetwork/node), checked 2026-11-04.
- Mysterium publishes its own Docker image, mysteriumnetwork/myst. [Source](https://hub.docker.com/r/mysteriumnetwork/myst), checked 2026-11-04.
- Settlement goes to a wallet you own; no phone number or ID is needed. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/mysterium.yml), checked 2026-11-04.
- The node project has run since 2017. [Source](https://github.com/mysteriumnetwork/node), checked 2026-11-04.
- Mysterium's site says the network is developed by Blockdev AG, Zug, Switzerland. [Source](https://www.mysterium.network/), checked 2026-11-06.

<a id="packetstream"></a>

### PacketStream

**Grade D**, 10 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [PacketStream](guides/packetstream.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Fair | Late or missing payouts reported in 2025 and 2026, others paid |
| Payout terms | Fair | PayPal only, 3% cashout fee |
| Account safety | Fair | Earnings tied to fraud can be withheld or reversed |
| Fit with how CashPilot runs it | Good | Own Docker image, packetstream/psclient |
| Traffic transparency | Fair | Proxy customers route traffic, no vetting described |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy in depth. |
| Identity checks | Good | No identity check, a PayPal address is enough |
| Support | Poor | No replies to negative reviews, unanswered emails |
| Earnings realism | Unknown | Two Trustpilot reviewers report close to a year to reach the $5 minimum; two is below our user-reports threshold and we found no second source. |
| Longevity | Good | Named company under California law, running since 2018 |

**Cons**

- Trustpilot reviewers in 2025 and 2026 report payouts arriving late or not at all, and one long-time user says payouts slowed and then stopped; others in 2026 report being paid. [Source](https://www.trustpilot.com/review/packetstream.io), checked 2026-11-04.
- PayPal only, with a 3% cashout fee; users in countries PayPal does not serve have no other method. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms let PacketStream withhold, reverse or invalidate earnings it ties to fraud, manipulation or prohibited activity. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms say proxy customers and PacketStream itself route traffic through your connection; they describe no vetting of ordinary buyers. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- Trustpilot notes PacketStream has not replied to negative reviews; reviewers report unanswered emails. [Source](https://www.trustpilot.com/review/packetstream.io), checked 2026-11-04.

**Pros**

- PacketStream publishes its own Docker image, packetstream/psclient. [Source](https://hub.docker.com/r/packetstream/psclient), checked 2026-11-06.
- The terms only require a device and connection you own or may use. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms describe no identity check; a payout needs a PayPal address. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- The terms name PacketStream Inc. under California law. [Source](https://packetstream.io/terms-of-service/), checked 2026-11-04.
- PacketStream has run since 2018. [Source](https://proxyway.com/reviews/packetstream-proxies), checked 2026-11-04.

<a id="onocoy"></a>

### onocoy

**Grade D**, 9 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-11-30. Setup guide: [onocoy](guides/onocoy.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | onocoy documents how to claim rewards, but this review found no independent payout history. |
| Payout terms | Fair | Claims are paid in ONO to a Solana wallet. |
| Account safety | Fair | Fraudulent correction streams can cost the operator their unclaimed rewards. |
| Fit with how CashPilot runs it | Fair | onocoy specifies how to send data and leaves container use unaddressed. |
| Traffic transparency | Fair | onocoy describes the users of its data in broad categories. |
| Privacy | Good | The client scripts and Dockerfile are public. |
| Identity checks | Unknown | The claim guide describes connecting a wallet but does not document an identity-check policy. |
| Support | Unknown | The FAQ offers Discord help, but there is no evidence here about response times. |
| Earnings realism | Fair | Uptime, signal quality, and station density affect rewards. |
| Longevity | Good | The Swiss association dates to 2021. |

**Cons**

- Station rewards are claimed as ONO through a connected Solana wallet. [Source](https://docs.onocoy.com/documentation/3.-become-a-miner/4.-receive-rewards), checked 2026-11-30.
- onocoy says it bans accounts and forfeits unclaimed rewards for fraudulent correction streams. [Source](https://docs.onocoy.com/documentation/8.-faq-troubleshooting), checked 2026-11-30.
- The provider requires streams to meet its technical specifications. Its data-provision terms do not discuss containers. [Source](https://onocoy.com/terms-of-data-provisioning), checked 2026-11-30.
- onocoy lists construction, precision agriculture, and surveying as uses for its correction data. Its service announcement does not explain buyer vetting. [Source](https://onocoy.com/blog/introducing-onocoy-rtk-service-the-future-of-precision-positioning), checked 2026-11-30.
- Base rewards depend on signal quality, uptime, and the density of nearby stations. [Source](https://docs.onocoy.com/documentation/mining-rewards-breakdown), checked 2026-11-30.

**Pros**

- The RTKLIB wrapper used by CashPilot publishes its Dockerfile and scripts for forwarding receiver data. [Source](https://github.com/simeononsecurity/docker-rtklib-onocoy-rtkdirect), checked 2026-11-30.
- The onocoy Association was founded in Switzerland in 2021. [Source](https://onocoy.com/team), checked 2026-11-30.

<a id="proxybase"></a>

### ProxyBase

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [ProxyBase](guides/proxybase.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Our withdrawal of under $1 went through in October 2026 |
| Payout terms | Fair | Crypto only (USDC, POL, Litecoin), $0.20 minimum |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Good | Own peer client image, supports datacentre IPs |
| Traffic transparency | Unknown | We did not find who buys the traffic or how buyers are checked. |
| Privacy | Unknown | The peer client is closed source. |
| Identity checks | Good | Only an address typed into the request |
| Support | Unknown | No reports found. |
| Earnings realism | Fair | Says itself it is new, not the place to maximise earnings |
| Longevity | Fair | Old backend shut in 2026, old-image containers stopped earning |

**Cons**

- ProxyBase itself wrote in August 2025 that it is new and not yet the place to maximise earnings. [Source](https://github.com/engageub/InternetIncome/discussions/239), checked 2026-11-04.
- ProxyBase switched peer clients in 2026 and shut the old backend, so containers on the old image kept running and stopped earning. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/proxybase.md), checked 2026-11-04.
- Crypto only, as USDC on Polygon, POL or Litecoin, with no fiat method. The minimum is $0.20 and ProxyBase pays the network fee. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/proxybase.md), checked 2026-11-04.

**Pros**

- Our withdrawal of under $1 went through in October 2026. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/proxybase.md), checked 2026-11-04.
- A withdrawal needs only an address typed into the request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase.yml), checked 2026-11-04.
- ProxyBase publishes its own peer client image and supports datacentre IPs. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase.yml), checked 2026-11-04.

<a id="storj"></a>

### Storj

**Grade D**, 9 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Storj](guides/storj.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Fair | Pre-filing payments went into the bankruptcy claims process |
| Payout terms | Fair | 75%, 50%, 25% held over nine months, half back in month 16 |
| Account safety | Unknown | Nodes are permissionless; disqualification for lost data is the stated rule, and we found no pattern of disputes. |
| Fit with how CashPilot runs it | Good | Own Docker image, storjlabs/storagenode |
| Traffic transparency | Fair | Encrypted fragments, no IP routing, customers not described |
| Privacy | Good | Open-source node software (AGPL-3.0) |
| Identity checks | Good | No account, a wallet address and an email |
| Support | Unknown | No pattern found. |
| Earnings realism | Unknown | Not measured against a provider figure. |
| Longevity | Poor | Storj Labs filed for Chapter 11 in July 2026 |

**Cons**

- CoinDesk reported on 27 July 2026 that Storj Labs had filed for Chapter 11 bankruptcy protection. [Source](https://www.coindesk.com/business/2026/07/27/cloud-data-firm-storj-files-for-chapter-11-extending-a-week-of-crypto-failures-token-slides-16), checked 2026-11-04.
- Pre-filing payments to node operators went into the bankruptcy claims process. [Source](https://www.cryptotimes.io/2026/07/27/storj-files-for-chapter-11-pre-filing-node-operator-payments-in-limbo/), checked 2026-11-04.
- A new node has 75%, then 50%, then 25% of its earnings held in its first nine months; half comes back in month 16 and the rest only on a graceful exit. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/storj.md), checked 2026-11-04.
- Customers store encrypted file fragments and nobody routes traffic through your IP, but we did not find where Storj says who the customers are or how they are checked. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/storj.yml), checked 2026-11-04.

**Pros**

- The storage node software is open source under the AGPL-3.0. [Source](https://github.com/storj/storj), checked 2026-11-04.
- Storj publishes its own Docker image, storjlabs/storagenode. [Source](https://hub.docker.com/r/storjlabs/storagenode), checked 2026-11-04.
- No account: a wallet address and an email for operator notices. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/storage/storj.yml), checked 2026-11-04.
- Active nodes kept being paid after the filing. [Source](https://startupfortune.com/storj-labs-filed-for-chapter-11-bankruptcy-and-token-holders-are-last-in-line/), checked 2026-11-04.

<a id="xmrig"></a>

### XMRig (Monero CPU mining)

**Grade D**, 9 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-25. Setup guide: [XMRig (Monero CPU mining)](guides/xmrig.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool pays the wallet. We tested pool shares and did not verify a payout. |
| Payout terms | Fair | The pool sets its payout threshold and any payout fee. |
| Account safety | Unknown | Pool restrictions vary. We did not review account enforcement across pools. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | The miner submits shares to pools over outbound connections. |
| Privacy | Good | The source is public. The pool sees your payout address, worker name and IP address. |
| Identity checks | Good | MoneroOcean and SupportXMR let workers connect with a public Monero address. |
| Support | Unknown | We did not test support for XMRig or the pools. |
| Earnings realism | Fair | Hashrate and electricity prices vary by hardware and location. |
| Longevity | Unknown | We did not review the long-term operation of the pools. |

**Cons**

- A payout requires enough XMR to meet your pool threshold. [Source](https://api.moneroocean.stream/config), checked 2026-11-25.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-25.
- The extra electricity can cost more than the XMR earned. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/xmrig.md), checked 2026-11-25.

**Pros**

- The miner sends hashes to pools and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-25.
- The miner is open source and the image pins a signed upstream release. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-25.
- You can mine with a public Monero address without identifying yourself by name. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/xmrig.md), checked 2026-11-25.

<a id="honeygain"></a>

### Honeygain

**Grade D**, 8 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Honeygain](guides/honeygain.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Trustpilot withholds Honeygain's rating for a breach of its guidelines and says it removed fake reviews, so its review pages cannot show a payout record either way. We have not yet published a completed Honeygain payout of our own. |
| Payout terms | Poor | Unpaid earnings can be written off after 24 months |
| Account safety | Fair | Can suspend accounts and withhold or write off earnings |
| Fit with how CashPilot runs it | Good | Own Docker image, honeygain/honeygain |
| Traffic transparency | Fair | Traffic serves business clients, none named |
| Privacy | Unknown | The client is closed source. We did not find a published list of what the client collects beyond the privacy policy's general terms. |
| Identity checks | Fair | Tipalti needs SMS, name, address and date of birth before PayPal |
| Support | Unknown | Two recent Trustpilot reviews say support did not answer; two is not a pattern, and we have no ticket of our own. |
| Earnings realism | Fair | Earnings depend on demand and location, slow to reach $20 |
| Longevity | Good | Run by Honeygain UAB (Lithuania), founded 2019 |

**Cons**

- The terms let Honeygain write off earnings that reached the $20 threshold and were not paid out within 24 months, and treat earnings as expired after six months without use. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- The minimum is $20, and PayPal payouts go through Tipalti, which charges $2.02 per payment. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/honeygain.yml), checked 2026-11-04.
- The terms let Honeygain suspend an account and withhold or write off earnings it considers accumulated under false pretenses. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- Before the first PayPal payout, Tipalti makes you confirm a mobile number by SMS and give your name, address and date of birth. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/honeygain.yml), checked 2026-11-04.
- The terms say business clients use the traffic to gather publicly available web data, but name no client, and you cannot know which client uses your connection. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- Honeygain's own replies to low-earnings reviews say earnings depend on network demand and location; reviewers report taking a very long time to reach the $20 minimum. [Source](https://www.trustpilot.com/review/honeygain.com), checked 2026-11-04.

**Pros**

- Honeygain publishes its own Docker image, honeygain/honeygain. [Source](https://hub.docker.com/r/honeygain/honeygain), checked 2026-11-04.
- The terms name the operator, Honeygain UAB, registered in Vilnius, Lithuania. [Source](https://www.honeygain.com/terms-of-use/), checked 2026-11-04.
- Honeygain's press page says it was founded in 2019. [Source](https://www.honeygain.com/press-area/), checked 2026-11-04.

<a id="idlepay"></a>

### IdlePay

**Grade D**, 8 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-11-28. Setup guide: [IdlePay](guides/idlepay.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | No payout of our own yet, and we found no independent report of a payout arriving or failing. |
| Payout terms | Fair | Crypto only, $10 minimum, each payout reviewed by hand |
| Account safety | Fair | The terms let IdlePay keep the balance in some breaches |
| Fit with how CashPilot runs it | Good | Official Docker image, datacenter addresses accepted |
| Traffic transparency | Fair | Names the uses, not how customers are vetted |
| Privacy | Fair | Closed-source client, destination metadata collected |
| Identity checks | Fair | ID and selfie may be asked at any time |
| Support | Unknown | No ticket experience of our own and no repeated reports either way. |
| Earnings realism | Unknown | The per-GB rate is published, but we have not yet measured what one home IP earns. |
| Longevity | Fair | Proxiware LLC named, domain registered in May 2025 |

**Cons**

- Payouts are in USDT only, from $10, and each request is reviewed and sent by hand. After a new payout address is confirmed, every withdrawal pauses for 48 hours. [Source](https://idlepay.io/docs/payouts), checked 2026-11-28.
- The terms let IdlePay close the account and forfeit its earnings when identity documents or a Letter of Authorization are false, and reverse earnings it judges were produced in breach. [Source](https://idlepay.io/terms), checked 2026-11-28.
- The terms let IdlePay ask for a government ID, a selfie or liveness check and proof of address at any time, for example before a withdrawal once lifetime payouts pass a threshold, and pause withdrawals until it is done. [Source](https://idlepay.io/terms), checked 2026-11-28.
- The Bandwidth Sharing Agreement names the kinds of customers (web data collection, price and ad verification, testing) and says they are vetted, but does not list them or say how they are checked. [Source](https://idlepay.io/sharing-agreement), checked 2026-11-28.
- The client is published as binaries only, and the privacy policy says IdlePay records each connection's destination host and port, bytes and times. [Source](https://idlepay.io/privacy), checked 2026-11-28.
- The terms name the operator, Proxiware LLC, a Delaware company, but give no address or company history. [Source](https://idlepay.io/terms), checked 2026-11-28.
- The idlepay.io domain was registered on 30 May 2025, so the service is under two years old. [Source](https://rdap.identitydigital.services/rdap/domain/idlepay.io), checked 2026-11-28.

**Pros**

- IdlePay publishes its own multi-arch Docker image with fixed version tags, and its rules say datacenter addresses are welcome at their own rate. [Source](https://idlepay.io/docs/docker), checked 2026-11-28.
- IdlePay charges no withdrawal fee of its own; only the network fee comes out of the amount. [Source](https://idlepay.io/docs/payouts), checked 2026-11-28.
- The sharing agreement says your local network, private address ranges, the host itself and outgoing mail ports are always blocked, on IdlePay's servers and again in the app. [Source](https://idlepay.io/sharing-agreement), checked 2026-11-28.

<a id="srbminer-multi"></a>

### SRBMiner-Multi (GPU mining)

**Grade D**, 8 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-26. Setup guide: [SRBMiner-Multi (GPU mining)](guides/srbminer-multi.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool pays the wallet. We have not run the miner on a GPU or seen a payout yet. |
| Payout terms | Fair | The pool sets its payout threshold and fee. The miner keeps a share of hashing time. |
| Account safety | Unknown | Pool restrictions vary. We did not review account enforcement across pools. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | The miner submits work to the pool over an outbound connection. |
| Privacy | Fair | The miner is closed source. The pool sees your payout address, worker name and IP address. |
| Identity checks | Good | HeroMiners lets a miner connect with a public Pearl address. |
| Support | Unknown | We did not test support for the miner or the pools. |
| Earnings realism | Fair | Pearl is a new coin. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | Pearl launched in 2026. We did not review its long-term prospects. |

**Cons**

- The miner keeps 2% of hashing time on Pearl and 0.85% on Zano and Ravencoin. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-26.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-26.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-26.
- The GPU's electricity can cost more than the coins earned, and Pearl's price moves fast. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/srbminer-multi.md), checked 2026-11-26.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-26.
- You can mine Pearl on HeroMiners with a public address and no account. [Source](https://pearl.herominers.com/how-to-mine-pearl-prl/), checked 2026-11-26.

<a id="unmineable"></a>

### unMineable (CPU mining, paid in your coin)

**Grade D**, 8 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-26. Setup guide: [unMineable (CPU mining, paid in your coin)](guides/unmineable.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We tested pool shares and read the balance. We did not verify a payout. |
| Payout terms | Fair | Paid in the coin you choose once its threshold is reached, after a 0.75% platform fee with the referral code. |
| Account safety | Unknown | We did not review how unMineable handles disputes or withheld balances. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | The miner submits shares to unMineable over one outbound connection. |
| Privacy | Fair | The miner is open source. Address stats are public on unmineable.com by design. |
| Identity checks | Good | unMineable lets a worker mine to a public address without an account. |
| Support | Unknown | We did not test unMineable's support. |
| Earnings realism | Fair | Hashrate, electricity prices and unMineable's conversion rate vary. |
| Longevity | Unknown | We did not review unMineable's long-term operation. |

**Cons**

- unMineable keeps a 0.75% platform fee with the referral code and pays only from each coin's threshold. [Source](https://unmineable.com/referrals), checked 2026-11-26.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-26.
- The extra electricity can cost more than the coins earned. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/unmineable.md), checked 2026-11-26.
- Address stats, including the balance, are public to anyone who knows the address. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/unmineable.md), checked 2026-11-26.

**Pros**

- The miner sends hashes to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-26.
- You can mine to a public address in the coin you choose without creating an account. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/unmineable.md), checked 2026-11-26.

<a id="earnapp"></a>

### EarnApp

**Grade D**, 7 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [EarnApp](guides/earnapp.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Our $37.54 PayPal payout arrived as $36.81 in October 2026 |
| Payout terms | Good | $10 minimum for PayPal and Wise, with auto-redeem |
| Account safety | Fair | We found no repeated pattern of accounts banned at cash-out with the balance kept. Trustpilot withholds EarnApp's rating for a breach of its guidelines and says it removed fake reviews, so we did not count its reviews either way. |
| Fit with how CashPilot runs it | Poor | Help centre strictly prohibits Docker, VMs and home servers |
| Traffic transparency | Unknown | EarnApp is run by Bright Data; we did not find an EarnApp page that says how the buyers of the traffic are vetted. |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy in depth. |
| Identity checks | Unknown | We found no EarnApp page that lists what a payout asks for, and our own notes do not record it. |
| Support | Unknown | One Trustpilot review says a ticket was closed without a reply; one is not a pattern, and we have no ticket of our own. |
| Earnings realism | Unknown | We have not measured EarnApp's earnings per IP against any figure the provider publishes. |
| Longevity | Good | Owned by Bright Data, payments from Bright Data Ltd. |

**Cons**

- EarnApp's help centre says installing it in Docker containers, virtual machines, hosting services or home servers is strictly prohibited, which is how CashPilot runs it. [Source](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers), checked 2026-11-04.
- The same help article says an account found running that way is terminated without notice and its pending payments are cancelled. [Source](https://help.earnapp.com/hc/en-us/articles/10199416541969--Can-I-install-EarnApp-on-Hosting-Services-Virtual-Machines-or-Dockers), checked 2026-11-04.

**Pros**

- Our PayPal payout arrived in October 2026, about 2% below the redeemed balance. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/earnapp.md), checked 2026-11-04.
- A $10 minimum for PayPal and Wise, with auto-redeem that pays out by itself. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnapp.yml), checked 2026-11-04.
- EarnApp belongs to Bright Data, and its PayPal payments arrive from Bright Data Ltd., a named company. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnapp.yml), checked 2026-11-04.

<a id="golem"></a>

### Golem Network

**Grade D**, 7 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Golem Network](guides/golem.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Payments are on-chain per task; we have no provider of our own to report. |
| Payout terms | Unknown | Payments are in GLM on Polygon; we did not find fees worth grading. |
| Account safety | Unknown | There is no account to ban. |
| Fit with how CashPilot runs it | Fair | You install the agent yourself, CashPilot cannot update it |
| Traffic transparency | Unknown | Requestors run tasks on your machine; we did not find how they are checked. |
| Privacy | Good | Open-source provider agent, yagna (GPL-3.0) |
| Identity checks | Good | No account, just a payout wallet |
| Support | Unknown | No pattern found. |
| Earnings realism | Unknown | Paid in GLM, a traded token. We found no source that compares what Golem suggests a provider earns with what providers report. |
| Longevity | Good | Golem Factory GmbH in Zug, network running for about ten years |

**Cons**

- CashPilot does not run Golem: you install the provider agent yourself, so CashPilot cannot deploy or update it for you. Golem documents running the provider in its own Docker image. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/golem.yml), checked 2026-11-04.

**Pros**

- The provider agent, yagna, is open source under the GPL-3.0. [Source](https://github.com/golemfactory/yagna), checked 2026-11-04.
- No account: you set a payout wallet in the provider setup. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/golem.yml), checked 2026-11-04.
- The network has run for about ten years. [Source](https://ownyourmind.ai/tokenomics/akash-vs-golem/), checked 2026-11-04.
- Golem's privacy policy names the operator, Golem Factory GmbH in Zug, Switzerland. [Source](https://www.golem.network/privacy), checked 2026-11-06.

<a id="kryptex-xmr"></a>

### Kryptex Pool (Monero)

**Grade D**, 7 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-30. Setup guide: [Kryptex Pool (Monero)](guides/kryptex-xmr.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex publishes a payout status guide. Actual payouts remain unverified. |
| Payout terms | Fair | Kryptex charges a 1% PPS+ pool fee and withdrawal fees vary by method. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilot runs it | Good | CashPilot runs its own pinned XMRig image against Kryptex Pool's published endpoint. |
| Traffic transparency | Good | Kryptex documents the pool endpoint where XMRig submits Monero shares. |
| Privacy | Unknown | The pool guide documents the email and worker name. Data handling beyond that remains unverified. |
| Identity checks | Unknown | Kryptex documents email verification for mining. Withdrawal identity checks remain unverified. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Fair | Hashrate and electricity prices vary by hardware and location. |
| Longevity | Unknown | Kryptex has operated for years, but no legal entity is named on primary pages. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-30.
- Kryptex Pool charges a 1% PPS+ fee on top of XMRig's 1% miner dev fee, and withdrawal fees vary by method. [Source](https://pool.kryptex.com/en/xmr), checked 2026-11-30.
- The extra electricity used by CPU mining can cost more than the XMR earned. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/kryptex-xmr.md), checked 2026-11-30.

**Pros**

- XMRig is open source and CashPilot runs a pinned, signed upstream release. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/xmrig/README.md), checked 2026-11-30.
- The miner sends hashes to Kryptex Pool's published endpoint and does not relay anyone else's traffic. [Source](https://pool.kryptex.com/en/xmr), checked 2026-11-30.

<a id="kryptex-quai"></a>

### Kryptex Pool (Quai)

**Grade D**, 7 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-29. Setup guide: [Kryptex Pool (Quai)](guides/kryptex-quai.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex pays the wallet. We have not run the miner on a GPU or seen a payout yet. |
| Payout terms | Fair | Kryptex pays from 100 QUAI after the coins confirm. The miner keeps 0.85% of hashing time. |
| Account safety | Unknown | There is no account. We did not review how Kryptex treats wallet-only miners. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Quai shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees your Quai address, worker name and IP address. |
| Identity checks | Good | Kryptex Pool accepts a public Quai address with no account. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Unknown | We have not measured Quai earnings. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | Quai launched in 2025. We did not review its long-term prospects. |

**Cons**

- Kryptex does not convert Quai to Bitcoin yet, so you need a Quai wallet. [Source](https://pool.kryptex.com/en/quai-kawpow), checked 2026-11-29.
- Quai blocks take about two weeks to confirm, and Kryptex pays only confirmed coins. [Source](https://pool.kryptex.com/en/quai-kawpow), checked 2026-11-29.
- Kryptex keeps 1% of Quai rewards as its pool fee. [Source](https://pool.kryptex.com/en/quai-kawpow), checked 2026-11-29.
- SRBMiner-Multi keeps 0.85% of hashing time on Quai as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Quai shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/quai-kawpow), checked 2026-11-29.
- You can mine Quai on Kryptex Pool with a public address and no account. [Source](https://pool.kryptex.com/en/quai-kawpow), checked 2026-11-29.

<a id="noderr"></a>

### Noderr Micronodes

**Grade D**, 7 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-12-02. Setup guide: [Noderr Micronodes](guides/noderr.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Testnet beta: the provider says rewards are paid in batches; we have no payout reports yet. |
| Payout terms | Fair | Crypto only (testnet NODR on Base Sepolia), sent to the node wallet in batches designed to run weekly; no minimum published |
| Account safety | Unknown | There is no account in the usual sense; the identity is a wallet. |
| Fit with how CashPilot runs it | Fair | Own app or extension, CashPilot cannot deploy or update it |
| Traffic transparency | Fair | Says others' web traffic exits through your IP when sharing is on, not who sends it or how they are checked |
| Privacy | Fair | Wallet keys stay local; wallet address and score are public on-chain; setup counts on by default |
| Identity checks | Good | No account, the app generates a wallet |
| Support | Unknown | No reports found. |
| Earnings realism | Poor | Testnet NODR with no market value, up to 2.4 a day |
| Longevity | Fair | Noderr Foundation is named in the terms; its governance timelock on Base Sepolia dates from 13 Nov 2025; still a testnet, mainnet planned for Q4 2027 |

**Cons**

- Rewards are testnet NODR with no market value. The published cap is 0.1 NODR an hour and 2.4 NODR a day per wallet, paid in batches. [Source](https://docs.noderr.xyz/node-operators/micro-nodes/), checked 2026-12-02.
- With sharing on, other people's web traffic exits through your IP address. Noderr does not say who sends that traffic or how it checks them. [Source](https://docs.noderr.xyz/node-operators/micro-nodes/setup-and-installation), checked 2026-12-02.
- Wallet keys stay on the device, but wallet addresses and TrustFingerprint scores are public on-chain, and the app sends anonymous setup counts unless you turn them off. [Source](https://noderr.xyz/privacy), checked 2026-12-02.
- Still a testnet beta on Base Sepolia. [Source](https://docs.noderr.xyz/introduction/testnet-status), checked 2026-12-02.
- CashPilot does not run Noderr: you use the provider's own app or extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/noderr.yml), checked 2026-11-04.
- Rewards are paid only in testnet NODR, sent directly to the node wallet on Base Sepolia in batches. [Source](https://docs.noderr.xyz/introduction/testnet-status), checked 2026-12-02.

**Pros**

- No account: the app generates a wallet on first launch. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/noderr.yml), checked 2026-11-04.

<a id="urnetwork"></a>

### URnetwork

**Grade D**, 7 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [URnetwork](guides/urnetwork.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The payout system changed in October 2026; we have no completed claim of our own to report. |
| Payout terms | Poor | Unclaimed epochs expire, unlinked USDC payouts cancelled |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Good | Own Docker image, works on VPS and residential connections |
| Traffic transparency | Unknown | We did not find how buyers of the traffic are checked. |
| Privacy | Good | Provider client source code is published |
| Identity checks | Good | A claim needs only a Bittensor wallet you control |
| Support | Unknown | URnetwork's support answered our email about the new payout page; one ticket is not a record. |
| Earnings realism | Poor | Paid in SN25α subnet token, each claim costs TAO gas |
| Longevity | Fair | Formerly BringYour, the whitepaper carries the old name |

**Cons**

- Unclaimed epochs expire, and the old USDC payouts were cancelled for networks with no wallet linked within 30 days. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/urnetwork.yml), checked 2026-11-04.
- Since October 2026 rewards are paid in SN25α, a Bittensor subnet token, and each claim costs gas in TAO. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/urnetwork.yml), checked 2026-11-04.
- URnetwork was formerly BringYour; its archived whitepaper carries the old name. [Source](https://docs.ur.io/archive/whitepaper), checked 2026-11-04.

**Pros**

- URnetwork publishes the source code of its provider client. [Source](https://github.com/urnetwork/connect), checked 2026-11-04.
- URnetwork publishes its own Docker image, bringyour/community-provider, and works on VPS and residential connections. [Source](https://hub.docker.com/r/bringyour/community-provider), checked 2026-11-04.
- A claim needs only a Bittensor wallet you control. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/urnetwork.yml), checked 2026-11-04.

<a id="anyone-protocol"></a>

### Anyone Protocol

**Grade F**, 6 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Anyone Protocol](guides/anyone-protocol.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We have not published a reward claim of our own and found no pattern of reports. |
| Payout terms | Poor | Earns nothing without 100 ANYONE locked for 180 days |
| Account safety | Unknown | There is no account to ban. |
| Fit with how CashPilot runs it | Good | CashPilot builds its own image from published relay software |
| Traffic transparency | Poor | Relays other people's traffic unvetted, exits draw abuse |
| Privacy | Good | Open-source fork of Tor, under Tor's licence |
| Identity checks | Good | No account to sign up for, only a wallet |
| Support | Unknown | No pattern found. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- A relay earns nothing unless 100 ANYONE is locked for it for at least 180 days, and each reward claim is signed in your wallet. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- It relays other people's traffic by design, with no vetting of who they are; exit relays attract abuse complaints. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- The relay's identity, IP and uptime are published to the network directory, and any ContactInfo you set is public for good. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.

**Pros**

- There is no account to sign up for. A relay needs only a wallet, with no identity check. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.
- The relay software is a published fork of Tor, under Tor's licence. [Source](https://github.com/anyone-protocol/ator-protocol), checked 2026-11-04.
- CashPilot builds its own image from Anyone's published relay software, which needs no account. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/anyone-protocol.yml), checked 2026-11-04.

<a id="bytelixir"></a>

### Bytelixir

**Grade F**, 6 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Bytelixir](guides/bytelixir.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Trustpilot 4.6 from 283 reviews, a few report missing payouts |
| Payout terms | Fair | Crypto only, minimum $5 (USDT) to $250 (Bitcoin) |
| Account safety | Unknown | No reports of banned accounts found. |
| Fit with how CashPilot runs it | Fair | Own app only, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | We could not load Bytelixir's terms. |
| Privacy | Unknown | The client is closed source; we could not load the privacy terms. |
| Identity checks | Good | Payout needs only a crypto address |
| Support | Unknown | Bytelixir replies to negative Trustpilot reviews, typically within a day, but that is not a ticket answer; we have no ticket of our own and found no reports about tickets either way. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Unknown | We could not find the legal entity behind Bytelixir on a page that loaded. |

**Cons**

- Crypto only, and the minimum depends on the coin, from $5 for USDT to $250 for Bitcoin. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bytelixir.yml), checked 2026-11-04.
- CashPilot does not run Bytelixir: you use the provider's own app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bytelixir.yml), checked 2026-11-04.

**Pros**

- Trustpilot rates it 4.6 from 283 reviews, most of them praising crypto payouts; a few report payouts not arriving. [Source](https://www.trustpilot.com/review/bytelixir.com), checked 2026-11-04.
- A payout needs only a crypto address typed into the request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bytelixir.yml), checked 2026-11-04.

<a id="clore-ai"></a>

### Clore.ai

**Grade F**, 6 of 20 points, 3 of 10 criteria unchecked, reviewed 2026-11-27. Setup guide: [Clore.ai](guides/clore-ai.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no host payout reports either way and have not cashed out ourselves. |
| Payout terms | Fair | Crypto only, low minimums, an extra 15% fee on non-CLORE rentals |
| Account safety | Fair | Sole-discretion termination; forfeiture on prohibited use; no pattern of reports found |
| Fit with how CashPilot runs it | Fair | Own hosting agent on your GPU machine, not run by CashPilot |
| Traffic transparency | Fair | Forbidden uses listed; how renters are checked is not described |
| Privacy | Unknown | The installer is public on GitLab; we did not check whether the hosting agent itself is open source or what it reports. |
| Identity checks | Fair | No KYC for basic use; identity checks possible for large withdrawals |
| Support | Unknown | No ticket experience of our own and no pattern of reports found. |
| Earnings realism | Fair | Earns only while rented; Clore publishes ceilings, not averages |
| Longevity | Poor | No named legal entity in the terms or privacy policy |

**Cons**

- Neither the terms nor the privacy policy name a legal entity, and the terms leave the governing jurisdiction to a later version. [Source](https://docs.clore.ai/legal/terms-of-service), checked 2026-11-27.
- Clore may suspend or close an account at its sole discretion, and a prohibited use can lead to forfeiture of funds. [Source](https://docs.clore.ai/legal/terms-of-service), checked 2026-11-27.
- Payouts are crypto only (CLORE, BTC, USDT or USDC), and Clore takes an extra 15% of a rental the renter pays in BTC, USDT or USDC, unless the host locks CLORE to cut it. [Source](https://docs.clore.ai/for-hosts/host-fees), checked 2026-11-27.
- A host is paid only for rented minutes, and Clore's figure for an RTX 4090 is a ceiling ("up to ~$490/month") for a single card. [Source](https://clore.ai/host-4090.html), checked 2026-11-27.
- Basic use needs no KYC, but Clore may ask for identity verification for large withdrawals or compliance cases. [Source](https://docs.clore.ai/help/faq), checked 2026-11-27.
- Renters run any public Docker image on your machine. The terms list forbidden uses (malware, DDoS, CSAM and more), but we found no description of how renters are checked. [Source](https://docs.clore.ai/legal/terms-of-service), checked 2026-11-27.
- CashPilot does not run Clore.ai: you install Clore's hosting agent on your own GPU machine (Ubuntu 22.04 or newer, or HiveOS), so CashPilot cannot deploy or update it for you. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/clore-ai.yml), checked 2026-11-27.

**Pros**

- Clore keeps 5% of an on-demand rental (1.25% on spot) when the renter pays in CLORE, with no extra fee. [Source](https://docs.clore.ai/for-hosts/host-fees), checked 2026-11-27.

<a id="kryptex-ergo"></a>

### Kryptex Pool (Ergo)

**Grade F**, 6 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-29. Setup guide: [Kryptex Pool (Ergo)](guides/kryptex-ergo.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex publishes a payout status guide. Actual payouts remain unverified. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. The miner keeps 1% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Ergo shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Unknown | Kryptex documents email verification for mining. Withdrawal identity checks remain unverified. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Unknown | We have not measured Ergo earnings. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | We did not review Ergo's long-term prospects. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-29.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-29.
- Kryptex keeps 1% of Ergo rewards as its pool fee. [Source](https://pool.kryptex.com/en/erg), checked 2026-11-29.
- SRBMiner-Multi keeps 1% of hashing time on Ergo as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Ergo shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/erg), checked 2026-11-29.

<a id="kryptex-pearl"></a>

### Kryptex Pool (Pearl)

**Grade F**, 6 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-25. Setup guide: [Kryptex Pool (Pearl)](guides/kryptex-pearl.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex publishes a payout status guide. Actual payouts remain unverified. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilot runs it | Good | The KRig release license permits downloads and use by mining software. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where KRig submits Pearl shares. |
| Privacy | Unknown | The pool guide documents the email and worker name. Data handling beyond that remains unverified. |
| Identity checks | Unknown | Kryptex documents email verification for mining. Withdrawal identity checks remain unverified. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Unknown | Kryptex publishes a hashrate calculator. Its estimate remains untested on CashPilot hardware. |
| Longevity | Unknown | Kryptex publishes release notes. Long-term payout continuity remains unverified. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-25.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-25.

**Pros**

- KRig's license permits downloading the release and running it from mining software. [Source](https://github.com/kryptex/krig-miner/blob/v1.8.2/LICENSE), checked 2026-11-25.
- KRig uses a published TLS endpoint to submit Pearl shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/prl), checked 2026-11-25.

<a id="kryptex-quantus"></a>

### Kryptex Pool (Quantus)

**Grade F**, 6 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-28. Setup guide: [Kryptex Pool (Quantus)](guides/kryptex-quantus.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex publishes a payout status guide. Actual payouts remain unverified. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilot runs it | Good | The KRig release license permits downloads and use by mining software. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where KRig submits Quantus shares. |
| Privacy | Unknown | The pool guide documents the email and worker name. Data handling beyond that remains unverified. |
| Identity checks | Unknown | Kryptex documents email verification for mining. Withdrawal identity checks remain unverified. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Unknown | Quantus is a new coin. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | Quantus is a new coin. We did not review its long-term prospects. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-28.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-28.
- Kryptex keeps 3% of Quantus rewards as its pool fee. [Source](https://pool.kryptex.com/en/qtc), checked 2026-11-28.

**Pros**

- KRig's license permits downloading the release and running it from mining software. [Source](https://github.com/kryptex/krig-miner/blob/v1.8.2/LICENSE), checked 2026-11-28.
- KRig uses a published TLS endpoint to submit Quantus shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/qtc), checked 2026-11-28.

<a id="kryptex-ravencoin"></a>

### Kryptex Pool (Ravencoin)

**Grade F**, 6 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-29. Setup guide: [Kryptex Pool (Ravencoin)](guides/kryptex-ravencoin.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex publishes a payout status guide. Actual payouts remain unverified. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. The miner keeps 0.85% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Ravencoin shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Unknown | Kryptex documents email verification for mining. Withdrawal identity checks remain unverified. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Unknown | We have not measured Ravencoin earnings. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | We did not review Ravencoin's long-term prospects. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-29.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-29.
- Kryptex keeps 1% of Ravencoin rewards as its pool fee. [Source](https://pool.kryptex.com/en/rvn), checked 2026-11-29.
- SRBMiner-Multi keeps 0.85% of hashing time on Ravencoin as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Ravencoin shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/rvn), checked 2026-11-29.

<a id="kryptex-xelis"></a>

### Kryptex Pool (Xelis)

**Grade F**, 6 of 20 points, 5 of 10 criteria unchecked, reviewed 2026-11-29. Setup guide: [Kryptex Pool (Xelis)](guides/kryptex-xelis.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Kryptex publishes a payout status guide. Actual payouts remain unverified. |
| Payout terms | Fair | Kryptex holds a BTC balance and charges fees that vary by withdrawal method. The miner keeps 1.5% of hashing time. |
| Account safety | Fair | The terms give six months before Kryptex can suspend an inactive account. |
| Fit with how CashPilot runs it | Fair | CashPilot can run the miner on an owned machine. Check hosting terms before using a VPS. |
| Traffic transparency | Good | Kryptex documents the TLS endpoint where SRBMiner-Multi submits Xelis shares. |
| Privacy | Fair | The miner is closed source. Kryptex sees the account email, worker name and IP address. |
| Identity checks | Unknown | Kryptex documents email verification for mining. Withdrawal identity checks remain unverified. |
| Support | Unknown | Kryptex lists support channels. Response times remain unverified. |
| Earnings realism | Unknown | We have not measured Xelis earnings. Its price, difficulty and your power price decide the result. |
| Longevity | Unknown | We did not review Xelis's long-term prospects. |

**Cons**

- Kryptex can suspend inactive accounts at six months and delete them at one year. [Source](https://www.kryptex.com/terms-and-conditions), checked 2026-11-29.
- Withdrawal minimums and fees vary by method. [Source](https://www.kryptex.com/en/fees), checked 2026-11-29.
- Kryptex keeps 1% of Xelis rewards as its pool fee. [Source](https://pool.kryptex.com/en/xel), checked 2026-11-29.
- SRBMiner-Multi keeps 1.5% of hashing time on Xelis as its miner fee. [Source](https://github.com/doktor83/SRBMiner-Multi/blob/3.9.0/README.md), checked 2026-11-29.
- The miner is closed source, so nobody outside its developer can audit what it runs. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- Some hosting providers prohibit cryptocurrency mining. [Source](https://www.hetzner.com/legal/cloud-server/), checked 2026-11-29.

**Pros**

- The miner sends work to the pool and does not relay anyone else's traffic. [Source](https://github.com/GeiserX/CashPilot/blob/main/images/srbminer-multi/README.md), checked 2026-11-29.
- SRBMiner-Multi uses a published TLS endpoint to submit Xelis shares to Kryptex Pool. [Source](https://pool.kryptex.com/en/xel), checked 2026-11-29.

<a id="proxybase-xyz"></a>

### ProxyBase Markets

**Grade F**, 6 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [ProxyBase Markets](guides/proxybase-xyz.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no independent payout reports and have no payout of our own. |
| Payout terms | Fair | USDC on Tempo Chain, to an EVM address whose key you hold |
| Account safety | Unknown | There is no account in the usual sense; the client mints its own wallet. |
| Fit with how CashPilot runs it | Good | Own client image, accepts datacentre connections |
| Traffic transparency | Fair | Sold as a SOCKS5 proxy, no buyer checks described |
| Privacy | Unknown | Not reviewed beyond our own disclosure notes. |
| Identity checks | Good | Earn page says no KYC, $1 payout |
| Support | Unknown | No reports found. |
| Earnings realism | Unknown | Search summaries of its marketing pages quote $1.80 per GB and $54 to $90 a month for one device, far above our catalog estimate of $0 to $15, but the pages did not load for us to check. |
| Longevity | Unknown | We could not confirm the company behind ProxyBase Markets or how long it has run. |

**Cons**

- Payouts are USDC on Tempo Chain, to any EVM address whose key you hold. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase-xyz.yml), checked 2026-11-04.
- Your connection is sold as a SOCKS5 proxy to marketplace buyers; we found no description of how buyers are checked. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase-xyz.yml), checked 2026-11-04.

**Pros**

- Its own earn page is titled as needing no KYC, with a $1 payout. [Source](https://proxybase.xyz/earn/sell-internet), checked 2026-11-04.
- ProxyBase publishes its own client image and accepts datacentre connections. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxybase-xyz.yml), checked 2026-11-04.

<a id="repocket"></a>

### Repocket

**Grade F**, 6 of 20 points, 2 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Repocket](guides/repocket.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Poor | Reviewers report rejected withdrawals, chasing payment |
| Payout terms | Poor | Earnings can be forfeited on suspicion, PayPal removed |
| Account safety | Poor | Reviewers report cancelled payouts and balances reset to zero |
| Fit with how CashPilot runs it | Good | Own Docker image, terms allow containers you own |
| Traffic transparency | Fair | Partners use your capacity, who they are is not said |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy in depth. |
| Identity checks | Fair | Verification can be required at any time, payouts depend on it |
| Support | Fair | No replies to negative reviews, messages ignored |
| Earnings realism | Unknown | Reviewers report very small amounts, but we have not measured Repocket's earnings against a provider figure. |
| Longevity | Fair | Current terms name Repocket Pte. Ltd., older ones no company |

**Cons**

- Several Trustpilot reviewers report cancelled payouts and balances reset to zero; one says support cited irregular bandwidth earnings. The page rates Repocket 2.7 and notes it has not replied to negative reviews. [Source](https://www.trustpilot.com/review/repocket.com), checked 2026-11-04.
- Reviewers report rejected withdrawals and having to chase payment. [Source](https://www.trustpilot.com/review/repocket.com), checked 2026-11-04.
- Repocket's payment policy lets it reverse, cancel or permanently forfeit earnings whenever it suspects they are invalid, and forfeit the unpaid earnings of a dormant account. [Source](https://repocket.com/payment-and-rewards-policy), checked 2026-11-04.
- The same policy lets Repocket add, remove or replace payout methods at any time without notice; PayPal was removed. [Source](https://repocket.com/payment-and-rewards-policy), checked 2026-11-04.
- The terms say Repocket may require identity or account verification at any time, and payout eligibility depends on it. [Source](https://repocket.com/terms-and-conditions), checked 2026-11-04.
- The terms say Repocket and its partners use the network capacity, but do not say who the partners are or how they are vetted. [Source](https://repocket.com/terms-and-conditions), checked 2026-11-04.
- Trustpilot notes Repocket has not replied to negative reviews, and reviewers say messages are ignored. [Source](https://www.trustpilot.com/review/repocket.com), checked 2026-11-04.
- The current terms name Repocket Pte. Ltd. in Singapore; older terms named no company. [Source](https://repocket.com/terms-and-conditions), checked 2026-11-04.

**Pros**

- Repocket publishes its own Docker image, repocket/repocket, and its terms allow containers you own. [Source](https://repocket.com/terms-and-conditions), checked 2026-11-04.
- The minimum is low: $4 before the first payout and $2 after it. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/repocket.yml), checked 2026-11-04.

<a id="bitping"></a>

### Bitping

**Grade F**, 5 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Bitping](guides/bitping.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no repeated user reports either way and have not published a payout of our own. |
| Payout terms | Fair | Paid in SOL, new empty wallets may need funding first |
| Account safety | Unknown | We found no Bitping terms page or reports of bans. |
| Fit with how CashPilot runs it | Good | Help says servers and Docker containers are supported |
| Traffic transparency | Unknown | Bitping sells network monitoring from your connection; we found no page on who the customers are or how they are checked. |
| Privacy | Unknown | The node is closed source; we did not find a privacy page specific to node runners. |
| Identity checks | Good | Only a Solana address per withdrawal |
| Support | Unknown | No repeated reports found either way. |
| Earnings realism | Unknown | Not measured against a provider figure. |
| Longevity | Unknown | We did not find the legal entity behind Bitping. |

**Cons**

- Withdrawals are paid in Solana (SOL), to an address you type into each request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bitping.yml), checked 2026-11-04.
- Bitping's help says a withdrawal to a new, empty Solana wallet may fail until you fund that wallet with a little SOL yourself. [Source](https://bitping.com/help/nodes/troubleshooting-solana-payouts), checked 2026-11-04.

**Pros**

- Bitping's help says servers and Docker containers are supported. [Source](https://bitping.com/help/nodes/installing-the-node), checked 2026-11-04.
- A withdrawal needs only a Solana address typed into the request. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bitping.yml), checked 2026-11-04.

<a id="earnfm"></a>

### Earn.fm

**Grade F**, 5 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Earn.fm](guides/earnfm.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Two Trustpilot reviewers report a late or missing payout and others report fast payouts; neither side reaches our user-reports threshold. |
| Payout terms | Fair | $15 minimum, $1 to $3 USDT fee, bank wire from $1,000 |
| Account safety | Unknown | One Trustpilot reviewer alleges bans for criticism; one report is not a pattern. |
| Fit with how CashPilot runs it | Good | Own Docker image, earnfm/earnfm-client |
| Traffic transparency | Unknown | Earn.fm's terms page leads to the business terms of InfiniteProxies; we found no page that says how buyers are vetted. |
| Privacy | Unknown | The client is closed source. One reviewer says a deleted account stayed in the database; one report is not a pattern. |
| Identity checks | Fair | Billing profile with legal name and address first |
| Support | Fair | Reviewers report email and Discord support not answering |
| Earnings realism | Unknown | Not measured. |
| Longevity | Unknown | We could not find the legal entity behind Earn.fm on its own pages. |

**Cons**

- A $15 minimum, a $1 to $3 fee on USDT, and a bank wire only from $1,000. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnfm.yml), checked 2026-11-04.
- Before the first payout you fill in a billing profile with your legal name and address. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/earnfm.yml), checked 2026-11-04.
- Reviewers in 2025 report support on email and Discord not answering; Trustpilot notes Earn.fm has not replied to negative reviews. [Source](https://www.trustpilot.com/review/earn.fm), checked 2026-11-04.

**Pros**

- Earn.fm publishes its own Docker image, earnfm/earnfm-client. [Source](https://hub.docker.com/r/earnfm/earnfm-client), checked 2026-11-04.

<a id="ebesucher"></a>

### Ebesucher

**Grade F**, 5 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Ebesucher](guides/ebesucher.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | eBesucher says it has paid out over one million euros; we found no recent independent reports either way. |
| Payout terms | Good | From 2 euros by PayPal or SEPA, at least weekly, no fee |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Browser extension, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | The surfbar shows advertisers' pages; we did not find how advertisers are checked. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented on pages we read. |
| Support | Unknown | No reports found. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Good | TurboAd GmbH in Germany, running since 2002 |

**Cons**

- CashPilot does not run eBesucher: it is a browser extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/ebesucher.yml), checked 2026-11-04.

**Pros**

- Payouts from 2 euros by PayPal or SEPA, at least weekly, with no fee. [Source](https://www.ebesucher.com/earn-money/get-paid-to-surf), checked 2026-11-04.
- eBesucher has run since 2002. [Source](https://www.ebesucher.com/earn-money/beermoney), checked 2026-11-04.
- The imprint names the operator, TurboAd GmbH, registered in Berlin-Charlottenburg (HRB 160730 B). [Source](https://www.ebesucher.com/imprint), checked 2026-11-06.

<a id="flux"></a>

### Flux

**Grade F**, 5 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Flux](guides/flux.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Rewards are paid per block on-chain; we have no node of our own to report. |
| Payout terms | Fair | Smallest node tier locks 1,000 FLUX as collateral |
| Account safety | Unknown | Nodes that fail Flux benchmarks stop earning; we found no pattern of disputes. |
| Fit with how CashPilot runs it | Fair | Own node software, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Good | Open-source daemon (MIT) |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Fair | Block reward drops 10% a year, small tiers weak in dollars |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- The smallest node tier needs 1,000 FLUX locked as collateral. [Source](https://runonflux.com/fluxnodes/), checked 2026-11-04.
- The block reward drops 10% every year, and a 2026 guide found small-tier rewards weak in dollar terms. [Source](https://www.depinrun.com/guides/fluxnode-operator-guide), checked 2026-11-04.
- CashPilot does not run Flux: you use the provider's own node software, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/flux.yml), checked 2026-11-04.

**Pros**

- The Flux daemon is open source under the MIT licence. [Source](https://github.com/RunOnFlux/fluxd), checked 2026-11-04.

<a id="iproyal"></a>

### IPRoyal Pawns

**Grade F**, 5 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [IPRoyal Pawns](guides/iproyal.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Trustpilot withholds the rating of pawns.app for a breach of its guidelines and says it removed fake reviews, so its payout reviews cannot be taken at face value. We have not yet published a completed payout of our own. |
| Payout terms | Fair | PayPal 4% fee via Tremendous, payouts reviewed up to 72 hours |
| Account safety | Fair | One Trustpilot reviewer says an account was blocked during a withdrawal after a phone number was mistyped; we could not confirm a wider pattern on the page. |
| Fit with how CashPilot runs it | Poor | No servers, VPNs or proxies, one device per IP |
| Traffic transparency | Fair | Business clients route traffic, you cannot see which |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy in depth. |
| Identity checks | Fair | SMS phone check first, email code every payout |
| Support | Unknown | No repeated support complaint found and no ticket of our own. |
| Earnings realism | Unknown | We have not measured Pawns earnings per IP against a provider figure. |
| Longevity | Fair | Pawns.App Ltd, incorporated in England and Wales on 28 October 2024 |

**Cons**

- The terms say an account can be blocked without prior notice for abuse of withdrawal conditions or multiple accounts, and its earnings may then not be paid out. [Source](https://pawns.app/terms-of-use/), checked 2026-11-04.
- The terms say Pawns does not allow any servers, VPNs or proxy services for traffic sharing, and only one device per IP. [Source](https://pawns.app/terms-of-use/), checked 2026-11-04.
- PayPal costs 4% (at least $0.25) through Tremendous, and every payout is reviewed for up to 72 hours. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/iproyal.yml), checked 2026-11-04.
- The first payout needs an SMS check of your phone number, and every payout a code sent by email. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/iproyal.yml), checked 2026-11-04.
- The privacy policy names the operator, Pawns.App Ltd (company 16043795 in England and Wales), which Companies House shows was incorporated on 28 October 2024, under three years ago. [Source](https://pawns.app/privacy-policy/), checked 2026-11-06.
- The terms say Pawns and its business clients route traffic through your device, and that you cannot identify which client uses it. [Source](https://pawns.app/terms-of-use/), checked 2026-11-04.

**Pros**

- A $5 minimum, with gift cards at no fee. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/iproyal.yml), checked 2026-11-04.

<a id="sentinel-dvpn"></a>

### Sentinel dVPN

**Grade F**, 5 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Sentinel dVPN](guides/sentinel-dvpn.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Payments are on-chain per session or per hour; we have no node of our own to report. |
| Payout terms | Fair | Paid in P2P token, 20% of each payment goes to stakers |
| Account safety | Unknown | There is no account to ban; nodes are permissionless. |
| Fit with how CashPilot runs it | Fair | Own node software, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | VPN users route their traffic through your node; the protocol does not vet them. |
| Privacy | Good | Node source code published under its own licence |
| Identity checks | Unknown | Not documented beyond a wallet. |
| Support | Unknown | No pattern found. |
| Earnings realism | Unknown | Hosts set their own prices; we found no published earnings figures to compare. |
| Longevity | Fair | Token renamed SENT to DVPN in 2021, then P2P in 2025 |

**Cons**

- Payments are in the P2P token, and 20% of every bandwidth payment goes to stakers rather than the node host. [Source](https://docs.sentinel.co/dvpn-nodes/earnings), checked 2026-11-04.
- The token was renamed from SENT to DVPN in 2021 and from DVPN to P2P in 2025. [Source](https://medium.com/sentinel/sentinel-is-changing-its-ticker-from-dvpn-to-p2p-with-its-ai-data-layer-launch-e5fde9443e6b), checked 2026-11-04.
- CashPilot does not run Sentinel: you use the provider's own node software, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/sentinel-dvpn.yml), checked 2026-11-04.

**Pros**

- Sentinel publishes its node source code under its own open source licence. [Source](https://github.com/sentinel-official/sentinel-dvpnx), checked 2026-11-04.

<a id="traffmonetizer"></a>

### Traffmonetizer

**Grade F**, 5 of 20 points, 4 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Traffmonetizer](guides/traffmonetizer.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Poor | Trustpilot 1.9, payouts pending for weeks or missing |
| Payout terms | Fair | Crypto, or bank wire from $1,000, PayPal gone |
| Account safety | Unknown | We found no repeated reports of banned accounts and could not read the current terms on suspension. |
| Fit with how CashPilot runs it | Fair | Terms allow only a residential IP and forbid servers, VPNs and proxies |
| Traffic transparency | Unknown | We could not find a page that says who buys the traffic or how buyers are checked. |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy in depth. |
| Identity checks | Good | Only a crypto address confirmed by email |
| Support | Poor | Live chat and email not answering, sometimes for weeks |
| Earnings realism | Fair | Four reviewers from 2023 to 2025 report very slow earnings |
| Longevity | Unknown | A third-party summary names Bytemarket OU in Estonia as the operator; we could not confirm it on Traffmonetizer's own pages. |

**Cons**

- Trustpilot rates it 1.9; reviewers from 2023 to November 2026 report payouts pending for weeks, or marked completed with no matching transaction. [Source](https://www.trustpilot.com/review/traffmonetizer.com), checked 2026-11-04.
- The same reviewers report live chat and email support not answering, sometimes for weeks. [Source](https://www.trustpilot.com/review/traffmonetizer.com), checked 2026-11-04.
- Crypto or a bank wire from $1,000 only; PayPal is gone, and a request pays whole dollars only. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/traffmonetizer.yml), checked 2026-11-04.
- Traffmonetizer's terms allow only a residential IP and forbid servers, VPNs and proxies, so a machine on a hosting connection breaks them. [Source](https://traffmonetizer.io/terms-of-service), checked 2026-11-29.
- Four Trustpilot reviewers from 2023 to 2025 report very slow earnings, such as one cent a day across four devices, or almost two years to reach $10. [Source](https://www.trustpilot.com/review/traffmonetizer.com), checked 2026-11-04.

**Pros**

- A payout needs only a saved crypto address confirmed by email; the dashboard may ask for a messenger contact. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/traffmonetizer.yml), checked 2026-11-04.
- Traffmonetizer publishes its own Docker image, traffmonetizer/cli_v2. [Source](https://hub.docker.com/r/traffmonetizer/cli_v2), checked 2026-11-04.

<a id="helium"></a>

### Helium

**Grade F**, 4 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Helium](guides/helium.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Rewards are paid on-chain; we found no pattern of missing rewards. |
| Payout terms | Unknown | Rewards are in HNT; we did not find fees or minimums worth grading. |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own hotspot hardware, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Good | Open-source gateway software (Apache-2.0) |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | PoC rewards retired 6 July 2026, now paid only for data carried |
| Longevity | Fair | Reward model changed by vote, CEO left, HNT fell about 96% |

**Cons**

- HIP 149 retired Proof-of-Coverage rewards on 6 July 2026; IoT hotspots now earn only for data they carry, and more than 114,000 of them carried none. [Source](https://heliumgeek.com/faq/what-is-hip149.html), checked 2026-11-04.
- Helium's reward model has changed by vote several times, its CEO stepped down, and HNT fell about 96%. [Source](https://crypto.news/helium-ceo-amir-haleem-steps-down-as-hnt-token-extends-96-crash/), checked 2026-11-04.
- CashPilot does not run Helium: you use the provider's own hotspot hardware, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/helium.yml), checked 2026-11-04.

**Pros**

- The hotspot gateway software is open source under the Apache-2.0 licence. [Source](https://github.com/helium/gateway-rs), checked 2026-11-04.

<a id="ocean"></a>

### OCEAN

**Grade F**, 4 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-25. Setup guide: [OCEAN](guides/ocean.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We saw one on-chain payout to one address on mempool.space, which is not a record. No user reports were reviewed. |
| Payout terms | Fair | Bitcoin only, a 2% fee, and 0.01048576 BTC before an on-chain payout. Lightning payouts are opt-in. |
| Account safety | Unknown | There is no account to ban; we found no reports of withheld balances either way. |
| Fit with how CashPilot runs it | Fair | CashPilot runs nothing for OCEAN; it reads the balance of a miner you run yourself. |
| Traffic transparency | Unknown | A pool sells no traffic; it turns your hashrate into Bitcoin blocks. Not reviewed beyond that. |
| Privacy | Unknown | Not reviewed. Address stats are public on ocean.xyz by design. |
| Identity checks | Good | OCEAN needs only the Bitcoin address it pays. There is no account. |
| Support | Unknown | Not reviewed. |
| Earnings realism | Unknown | Earnings follow your own hashrate and the pool's luck. We did not compare OCEAN's estimates with real payouts. |
| Longevity | Unknown | OCEAN's documentation dates from November 2023. We did not check its legal entity. |

**Cons**

- Paid in Bitcoin only, and nothing is paid on-chain until your balance reaches 0.01048576 BTC. [Source](https://ocean.xyz/docs/lightning), checked 2026-11-25.
- A 2% pool fee, or 1% when you build your own block templates with DATUM. [Source](https://ocean.xyz/), checked 2026-11-25.
- CashPilot does not run a miner for OCEAN: you point your own hardware at the pool, and CashPilot only reads the balance. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/mining/ocean.yml), checked 2026-11-25.

**Pros**

- No account and no identity check. OCEAN asks only for the Bitcoin address it pays. [Source](https://ocean.xyz/), checked 2026-11-25.

<a id="proxylite"></a>

### ProxyLite

**Grade F**, 4 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [ProxyLite](guides/proxylite.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no user reports in a language we could check, and no payout of our own. |
| Payout terms | Good | $5 minimum, by crypto or PayPal |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Good | Own Docker image, accepts datacentre connections |
| Traffic transparency | Unknown | The author of a widely used installer for it warns that some of the traffic is used to send spam; one source, so not graded, but read it before running ProxyLite: https://github.com/spiritLHLS/proxylite-one-click-command-installation |
| Privacy | Unknown | The client is closed source. |
| Identity checks | Unknown | Not documented on pages we read. |
| Support | Unknown | No reports found. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Poor | Owner hidden in domain records, no named company found |

**Cons**

- The site's owner is hidden in its domain records, and we found no named company behind it. [Source](https://www.scamadviser.com/check-website/proxylite.ru), checked 2026-11-04.

**Pros**

- A $5 minimum, by crypto or PayPal. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/proxylite.yml), checked 2026-11-04.
- ProxyLite publishes a Docker image, proxylite/proxyservice, and accepts datacentre connections at a lower rate. [Source](https://hub.docker.com/r/proxylite/proxyservice), checked 2026-11-04.

<a id="vast-ai"></a>

### Vast.ai

**Grade F**, 4 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Vast.ai](guides/vast-ai.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no host complaint threads either way. |
| Payout terms | Good | No fee, Wise, PayPal or Stripe from $20, smaller balances roll forward |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own host software on your GPU machine, not run by CashPilot |
| Traffic transparency | Unknown | Renters run their own containers on your machine; we did not find how they are checked. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | A competitor's summary says hosts must complete identity, tax or business checks before choosing a payout method; we did not confirm it on Vast's own pages. |
| Support | Unknown | No pattern found. |
| Earnings realism | Fair | Earns only while rented, depends on rental type and reliability |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- A host earns only while rented, and Vast's own figures for a consumer GPU depend on rental type and reliability score. [Source](https://vast.ai/article/how-much-money-can-you-earn-renting-out-your-gpu-on-vast-ai), checked 2026-11-04.
- CashPilot does not run Vast.ai: you install Vast's host software on your own GPU machine, so CashPilot cannot deploy or update it for you. Vast builds hosting around Docker on a Linux host. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/vast-ai.yml), checked 2026-11-04.

**Pros**

- Vast says the rate a host sets is the rate it receives, with no fee deducted. [Source](https://vast.ai/hosting), checked 2026-11-04.
- Payouts go by Wise, PayPal or Stripe from a $20 minimum, invoiced weekly; a smaller balance rolls forward to the next week. [Source](https://docs.vast.ai/host/payment), checked 2026-11-06.

<a id="bytebenefit"></a>

### Bytebenefit

**Grade F**, 3 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Bytebenefit](guides/bytebenefit.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Trustpilot has four reviews. Two say the PayPal and Stripe payout pages return a 404 and the money never arrived, and one says it was paid. Two matching reports is under our threshold for a pattern, so we could not grade it either way. |
| Payout terms | Unknown | The catalog records a $5 minimum paid by PayPal, but two reviewers say the PayPal and Stripe payout pages return a 404, so we cannot say the route works. |
| Account safety | Unknown | No reports either way. |
| Fit with how CashPilot runs it | Fair | Own app only, CashPilot cannot deploy or update it |
| Traffic transparency | Fair | Serves Infatica's clients, who are not named |
| Privacy | Unknown | The client is closed source; we did not review the privacy policy. |
| Identity checks | Unknown | Not documented on pages we read. |
| Support | Unknown | One Trustpilot reviewer says ByteBenefit support did not reply and Infatica's support sent them back to it; one is not a pattern. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Fair | Android app left Google Play in April 2026 after 17 months |

**Cons**

- The app's Google Play listing says your traffic serves web-intelligence requests by Infatica's clients, without saying who they are or how they are checked. [Source](https://play.google.com/store/apps/details?id=io.bytebenefit.app), checked 2026-11-04.
- The Android app left Google Play in April 2026 after 17 months. [Source](https://www.appbrain.com/app/bytebenefit/io.bytebenefit.app), checked 2026-11-04.
- CashPilot does not run ByteBenefit: you use the provider's own app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/bytebenefit.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="grass"></a>

### Grass

**Grade F**, 3 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Grass](guides/grass.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | First airdrop reached nearly 1.5 million claiming addresses |
| Payout terms | Poor | Season 2 rewards unclaimed by 22 January 2027 are lost |
| Account safety | Unknown | We found no repeated reports of banned accounts. |
| Fit with how CashPilot runs it | Fair | Own app or extension, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Grass sells web data scraped through your connection; we did not find how its buyers are checked. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Claims go to a wallet; we did not find what else a claim asks for. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | Season 2 estimates in single to low double-digit dollars |
| Longevity | Unknown | Grass is built by Wynd Network, a named and funded company; we did not confirm how long it has run. |

**Cons**

- Rewards come only through airdrop seasons. Long-running node operators reported season 2 estimates in the single to low double-digit dollar range. [Source](https://www.coingabbar.com/en/crypto-currency-news/grass-airdrop-season-2-claim-date-wallet-launch-price), checked 2026-11-04.
- Season 2 rewards not claimed by 22 January 2027 are lost for good. [Source](https://www.coingabbar.com/en/crypto-currency-news/grass-airdrop-season-2-claim-date-wallet-launch-price), checked 2026-11-04.
- The first airdrop drew a backlash over small rewards per point, diluted across more than two million users. [Source](https://beincrypto.com/grass-airdrop-sparks-outrage/), checked 2026-11-04.
- CashPilot does not run Grass: you use the provider's own app or extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/grass.yml), checked 2026-11-04.

**Pros**

- The first airdrop reached nearly 1.5 million claiming addresses. [Source](https://www.theblock.co/post/323805/grass-becomes-most-distributed-solana-airdrop-as-nearly-1-5-million-addresses-claim-tokens), checked 2026-11-04.

<a id="ionet"></a>

### io.net

**Grade F**, 3 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [io.net](guides/ionet.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no documented pattern of late or withheld supplier payouts. |
| Payout terms | Fair | Paid in IO token, payout model changed in 2026 |
| Account safety | Unknown | io.net removed virtual GPU workers from rewards in 2024; we found no pattern affecting real hardware. |
| Fit with how CashPilot runs it | Fair | Own worker software, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | Rewards came from emissions, GPUs sit idle most of the time |
| Longevity | Fair | About 1.8 million fake GPUs in April 2024, CEO stepped down |

**Cons**

- Supplier rewards were paid from token emissions regardless of paid jobs, and GPU owners report sitting idle most of the time. [Source](https://ownyourmind.ai/projects/io-net/), checked 2026-11-04.
- Rewards are in the IO token and the payout model changed in 2026 to a dollar-pegged engine. [Source](https://ownyourmind.ai/projects/io-net/), checked 2026-11-04.
- In April 2024 about 1.8 million fake GPUs tried to join through a leaked authentication token, and the CEO later stepped down before the token launch. [Source](https://www.theblock.co/news/defi/2024-04-28-solana-based-depin-io-net-ceo-claims-network-was-attacked-in-detailed-postmortem-291315), checked 2026-11-04.
- CashPilot does not run io.net: you use the provider's own worker software, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/ionet.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="nosana"></a>

### Nosana

**Grade F**, 3 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Nosana](guides/nosana.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no host reports either way. |
| Payout terms | Fair | Each host locks a NOS stake sized to its GPU price |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own host software, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Payouts go to a Solana wallet; we did not find other requirements. |
| Support | Unknown | No pattern found. |
| Earnings realism | Fair | Paid in NOS, dollar value moves with token and demand |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- Each host must lock a NOS stake sized to its GPU's hourly price. [Source](https://github.com/nosana-ci/network-proposals/blob/main/nnp/NNP-0001-tokenomics.md), checked 2026-11-04.
- Hosts are paid in NOS, so dollar earnings move with the token and with demand for their card. [Source](https://solanacompass.com/projects/nosana), checked 2026-11-04.
- CashPilot does not run Nosana: you use the provider's own host software, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/nosana.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="passiveapp"></a>

### PassiveApp

**Grade F**, 3 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [PassiveApp](guides/passiveapp.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no independent payout reports; the testimonials on its site are its own. |
| Payout terms | Good | PayPal, crypto and gift cards from a $3 minimum |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own desktop app, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No reports found. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Unknown | We found no named company. Mobile and Linux apps announced in early 2025 have not shipped. |

**Cons**

- CashPilot does not run PassiveApp: you use the provider's own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/passiveapp.yml), checked 2026-11-04.

**Pros**

- PassiveApp's site lists PayPal, crypto and gift cards from a $3 minimum. [Source](https://www.passiveapp.com/), checked 2026-11-04.

<a id="proxyrack"></a>

### ProxyRack

**Grade F**, 3 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [ProxyRack](guides/proxyrack.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | ProxyRack's Trustpilot reviews are mostly from proxy buyers; one peer reports payouts within three days and warns against deleting devices while a payout is pending. Not enough to judge. |
| Payout terms | Unknown | Third-party reviews disagree on the minimum ($5 or $20) and the help page did not load for us. |
| Account safety | Fair | Removing a device takes its earnings off your account |
| Fit with how CashPilot runs it | Good | Own Docker image, proxyrack/pop, datacentre IPs accepted |
| Traffic transparency | Unknown | We could not load the peer program's terms. |
| Privacy | Unknown | The client is closed source; we could not load the privacy terms. |
| Identity checks | Unknown | Not documented on pages we could load. |
| Support | Unknown | No peer-program pattern found. |
| Earnings realism | Unknown | Not measured. |
| Longevity | Unknown | We could not confirm the legal entity on a page that loaded. |

**Cons**

- ProxyRack's help centre says removing a device takes that device's earnings off your account, and they come back only if the same device is added again. [Source](https://help.proxyrack.com/en/articles/6532814-my-earnings-were-removed), checked 2026-11-04.

**Pros**

- ProxyRack publishes its own Docker image, proxyrack/pop, and accepts datacentre IPs at a lower rate. [Source](https://hub.docker.com/r/proxyrack/pop), checked 2026-11-04.

<a id="salad"></a>

### Salad

**Grade F**, 3 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Salad](guides/salad.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Good | Late-2026 reviews report quick PayPal cash-outs, one failed |
| Payout terms | Unknown | Rewards go through Salad's own storefront to PayPal or gift cards, with no crypto. Trustpilot's summary mentions regional payment problems, and two reviewers describe two different ones; that is below our user-reports threshold. |
| Account safety | Unknown | No pattern found. |
| Fit with how CashPilot runs it | Fair | Own desktop app, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Salad rents your GPU to its cloud customers; we did not find how they are checked. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented on pages we read. |
| Support | Unknown | No pattern found. |
| Earnings realism | Unknown | Trustpilot's own summary says some reviewers find earnings low, and one October 2026 reviewer says an RTX 3090 barely covered its electricity. That is one site, below our user-reports threshold, and we found no second source. |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- CashPilot does not run Salad: you use the provider's own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/compute/salad.yml), checked 2026-11-04.

**Pros**

- Several Trustpilot reviewers in October and November 2026 report PayPal cash-outs arriving quickly, some more than once; one reviewer in the same period says repeated cash-out attempts failed. [Source](https://www.trustpilot.com/review/salad.com), checked 2026-11-04.

<a id="blockcast"></a>

### Blockcast (BEACON)

**Grade F**, 2 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-30. Setup guide: [Blockcast (BEACON)](guides/blockcast.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | No token or cash payout exists yet; only points are tracked. |
| Payout terms | Poor | Points only with no published redemption schedule or token launch. |
| Account safety | Unknown | No reports of account bans or confiscated balances found. |
| Fit with how CashPilot runs it | Fair | CashPilot does not deploy blockcastd because it mounts /var/run/docker.sock as root. |
| Traffic transparency | Fair | BEACON is documented as outbound-only telemetry, but full telemetry payload details are not audited. |
| Privacy | Unknown | Privacy policy and telemetry retention were not audited. |
| Identity checks | Unknown | Not documented for future token claims. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | Rewards are points only with no settled token value. |
| Longevity | Unknown | Active open-source compose repo since March 2025, but long-term payout history does not exist yet. |

**Cons**

- Blockcast BEACON currently earns points only, with no launched token or cash payout schedule. [Source](https://github.com/Blockcast/beacon-docker-compose), checked 2026-11-30.
- Points have no settled monetary value and rewards are still listed as coming soon. [Source](https://github.com/Blockcast/beacon-docker-compose), checked 2026-11-30.
- CashPilot does not deploy Blockcast directly because its official compose stack mounts /var/run/docker.sock as root to manage sibling containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/docs/guides/blockcast.md), checked 2026-11-30.
- BEACON is documented as outbound-only telemetry, but the full telemetry payload and customer vetting are not detailed. [Source](https://github.com/Blockcast/beacon-docker-compose), checked 2026-11-30.

**Pros**

- None found.

<a id="nodepay"></a>

### Nodepay

**Grade F**, 2 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Nodepay](guides/nodepay.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The NC token launched in January 2025; we found no pattern of reports about claims either way. |
| Payout terms | Unknown | Sources disagree on whether earning now requires staking NC; not confirmed on Nodepay's own pages. |
| Account safety | Fair | Removed 300,000+ bot accounts, cancelled 17 billion points |
| Fit with how CashPilot runs it | Fair | Browser extension, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Claiming needs a Solana wallet; the email, Discord and X checks in the guide we read earn a bonus medal and are not required. We found nothing else on what a claim asks for. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | Points convert to NC token, value rests on the token |
| Longevity | Unknown | We did not confirm the company behind Nodepay. |

**Cons**

- In its first season review Nodepay removed more than 300,000 accounts it judged to be bots and cancelled 17 billion points. [Source](https://coinmarketcap.com/academy/article/nodepay-airdrop-guide-everything-you-need-to-know), checked 2026-11-04.
- Rewards are points converted to the NC token, so their value rests on the token. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/nodepay.yml), checked 2026-11-04.
- CashPilot does not run Nodepay: you use the provider's own browser extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/nodepay.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="supportxmr"></a>

### SupportXMR

**Grade F**, 2 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-25. Setup guide: [SupportXMR](guides/supportxmr.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Not reviewed. The pool's API lists payments for an address, but we did not check a payout ourselves. |
| Payout terms | Fair | Monero only, a 0.6% pool fee, and 0.1 XMR before an automatic payout (0.01 XMR on request, for a 0.001 XMR fee). |
| Account safety | Unknown | There is no account to ban; we found no reports of withheld balances either way. |
| Fit with how CashPilot runs it | Fair | CashPilot runs nothing for SupportXMR; it reads the balance of a miner you run yourself. |
| Traffic transparency | Unknown | A pool sells no traffic; it turns your hashrate into Monero blocks. Not reviewed beyond that. |
| Privacy | Unknown | Not reviewed. Address stats are public on supportxmr.com by design. |
| Identity checks | Unknown | The site asks only for a Monero address to show stats. We did not find a written policy that says so. |
| Support | Unknown | Not reviewed. |
| Earnings realism | Unknown | Earnings follow your own hashrate and the pool's luck. We did not compare estimates with real payouts. |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- Paid in Monero only, with a 0.6% pool fee and a 0.1 XMR default threshold before an automatic payout. [Source](https://www.supportxmr.com/script_min.js), checked 2026-11-25.
- CashPilot does not run a miner for SupportXMR: you point your own miner at the pool, and CashPilot only reads the balance. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/mining/supportxmr.yml), checked 2026-11-25.

**Pros**

- None found.

<a id="teneo"></a>

### Teneo Protocol

**Grade F**, 2 of 20 points, 6 of 10 criteria unchecked, reviewed 2026-11-27. Setup guide: [Teneo Protocol](guides/teneo.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no independent reports of Beacon Drop payouts and have none of our own. |
| Payout terms | Poor | USDC only as seasonal draw prizes; points become non-transferable $AGENTIC |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Native app, CashPilot cannot deploy or update it |
| Traffic transparency | Fair | Vetted business customers, vetting not described |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | No $TENEO launch date confirmed, Q2 2026 target passed |
| Longevity | Unknown | We did not confirm the company behind Teneo. |

**Cons**

- The Beacon's Fragments pay USDC only as prizes in seasonal draws, so running it does not earn a set amount. [Source](https://teneo-protocol.ai/beacon), checked 2026-11-27.
- Teneo says points will be consolidated into $AGENTIC, a non-transferable reward token, not the $TENEO token. [Source](https://teneo-protocol.ai/blog/the-first-step-towards-future-teneo-rewards), checked 2026-11-04.
- No $TENEO launch date, allocation or claim process had been confirmed by November 2026, after an earlier target of the second quarter of 2026 passed. [Source](https://blog.mexc.com/crypto-knowledge/teneo-airdrop-guide/), checked 2026-11-04.
- CashPilot does not run Teneo: you install the provider's own Beacon app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/teneo.yml), checked 2026-11-27.
- Teneo says the traffic comes from vetted business customers and blocks private addresses and abuse-prone ports, but does not say how it vets those customers. [Source](https://teneo-protocol.ai/beacon), checked 2026-11-27.

**Pros**

- None found.

<a id="uprock"></a>

### Uprock

**Grade F**, 2 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Uprock](guides/uprock.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no recent pattern of reports either way. |
| Payout terms | Fair | UPT tokens to a Solana wallet only, 250 UPT minimum |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own app or extension, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | One Google Play review reports an unanswered ticket; one is not a pattern. |
| Earnings realism | Poor | Paid in UPT tokens, value reported very low |
| Longevity | Unknown | We did not confirm the company behind UpRock. |

**Cons**

- UpRock's help centre says withdrawals are UPT tokens to a Solana wallet, with a 250 UPT minimum. [Source](https://help.uprock.com/en/articles/2057635-security-and-user-asset-protection-2fa-and-withdrawals), checked 2026-11-06.
- Rewards are UPT tokens; reviewers and a third-party review say their value is very low. [Source](https://paidfromsurveys.com/uprock-ai-earnings-review), checked 2026-11-04.
- CashPilot does not run UpRock: you use the provider's own app or extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/uprock.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="2miners-etc"></a>

### 2Miners ETC

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-11-25. Setup guide: [2Miners ETC](guides/2miners-etc.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool API lists payments. No wallet receipt was checked. |
| Payout terms | Fair | 2Miners lists a 1% pool fee and a minimum threshold of 0.1 ETC. |
| Account safety | Unknown | The pool shows stats by payout address. The review did not check reports of withheld balances. |
| Fit with how CashPilot runs it | Unknown | The pool setup guide lists supported miners. Its terms were not reviewed. |
| Traffic transparency | Unknown | The pool setup guide lists mining servers. The connection was not inspected. |
| Privacy | Unknown | The pool publishes account stats. Its data retention practices were not checked. |
| Identity checks | Unknown | The pool setup guide asks for a payout address. Identity rules for payouts were not checked. |
| Support | Unknown | The pool FAQ lists support options. No support request was tested. |
| Earnings realism | Unknown | The pool displays estimates. No estimate was compared with a payout. |
| Longevity | Unknown | The pool API answered during the check. Its operating history was not verified. |

**Cons**

- The pool charges a 1% fee and holds payouts until your threshold is reached. [Source](https://etc.2miners.com/), checked 2026-11-25.

**Pros**

- None found.

<a id="dawn"></a>

### Dawn Internet

**Grade F**, 1 of 20 points, 7 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Dawn Internet](guides/dawn.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | No token has been paid out yet. |
| Payout terms | Poor | Earns points, no token distribution confirmed by October 2026 |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Browser extension, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | Points have no settled value until a token launches |
| Longevity | Unknown | DAWN is built by Andrena, a named and funded US company; we did not confirm how long it has run. |

**Cons**

- The extension earns points; no token distribution to node operators had been confirmed by October 2026. [Source](https://www.airdropmeta.com/projects/dawn-internet), checked 2026-11-04.
- Points have no settled value until a token launches and its conversion is announced. [Source](https://airdropbuzz.com/airdrop/dawn-airdrop-guide), checked 2026-11-04.
- CashPilot does not run Dawn: you use the provider's own browser extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/dawn.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="deeper-network"></a>

### Deeper Network

**Grade F**, 1 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Deeper Network](guides/deeper-network.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no recent pattern of reports either way. |
| Payout terms | Unknown | Not documented on pages we read. |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own router hardware, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | Paid in DPR, tied to a slow-growing credit score |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- Mining rewards are in DPR and depend on a credit score that grows slowly or by staking DPR. [Source](https://deeper-network-inc.gitbook.io/deeper-connect-knowledge-base/faq/mining), checked 2026-11-04.
- CashPilot does not run Deeper Network: you use the provider's own router hardware, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/deeper-network.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="herominers-kas"></a>

### HeroMiners Kaspa

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-11-25. Setup guide: [HeroMiners Kaspa](guides/herominers-kas.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The pool API lists payments. No wallet receipt was checked. |
| Payout terms | Fair | HeroMiners lists a 0.9% pool fee, an hourly payment interval, and a minimum threshold of 1 KAS. |
| Account safety | Unknown | The pool uses payout addresses for its stats. The review did not check reports of withheld balances. |
| Fit with how CashPilot runs it | Unknown | The pool's Start page lists supported miners. Its terms were not reviewed. |
| Traffic transparency | Unknown | The pool's Start page lists mining servers. The connection was not inspected. |
| Privacy | Unknown | The pool's stats are public. Its data retention practices were not checked. |
| Identity checks | Unknown | The pool asks for a payout address to show stats. Identity rules for payouts were not checked. |
| Support | Unknown | The pool links to support channels. No support request was tested. |
| Earnings realism | Unknown | The pool displays estimates. No estimate was compared with a payout. |
| Longevity | Unknown | The pool API answered during the check. Its operating history was not verified. |

**Cons**

- The pool charges a 0.9% fee and holds payouts until your threshold is reached. [Source](https://kaspa.herominers.com/api/stats), checked 2026-11-25.

**Pros**

- None found.

<a id="kryptex-conflux"></a>

### Kryptex Pool (Conflux)

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Conflux)](guides/kryptex-conflux.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The current pool lists payout limits. Paid transactions have not been independently verified. |
| Payout terms | Unknown | Kryptex quotes its pool fee and native payout minimum. Account withdrawal fees vary by method. |
| Account safety | Unknown | The pool connection documentation covers account setup. We did not compare suspension or recovery reports. |
| Fit with how CashPilot runs it | Fair | Kryptex documents direct pool connections. We did not verify each hosting company’s mining rules. |
| Traffic transparency | Unknown | Kryptex publishes its pool addresses and login formats. We did not audit miner traffic. |
| Privacy | Unknown | The pool connection guide describes account and wallet logins. Retention was outside this review. |
| Identity checks | Unknown | The pool accepts wallet or account login. We did not review identity checks across withdrawal methods. |
| Support | Unknown | The pool links a help centre. We did not test response times. |
| Earnings realism | Unknown | The pool provides a hashrate calculator. We have no measurements against its estimates. |
| Longevity | Unknown | The pool is listed as active. We did not check the operator’s financial health. |

**Cons**

- You set up and run the miner outside CashPilot. [Source](https://pool.kryptex.com/en/cfx), checked 2026-12-03.

**Pros**

- None found.

<a id="kryptex-nexa"></a>

### Kryptex Pool (Nexa)

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Nexa)](guides/kryptex-nexa.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The current pool lists payout limits. Paid transactions have not been independently verified. |
| Payout terms | Unknown | Kryptex quotes its pool fee and native payout minimum. Account withdrawal fees vary by method. |
| Account safety | Unknown | The pool connection documentation covers account setup. We did not compare suspension or recovery reports. |
| Fit with how CashPilot runs it | Fair | Kryptex documents direct pool connections. We did not verify each hosting company’s mining rules. |
| Traffic transparency | Unknown | Kryptex publishes its pool addresses and login formats. We did not audit miner traffic. |
| Privacy | Unknown | The pool connection guide describes account and wallet logins. Retention was outside this review. |
| Identity checks | Unknown | The pool accepts wallet or account login. We did not review identity checks across withdrawal methods. |
| Support | Unknown | The pool links a help centre. We did not test response times. |
| Earnings realism | Unknown | The pool provides a hashrate calculator. We have no measurements against its estimates. |
| Longevity | Unknown | The pool is listed as active. We did not check the operator’s financial health. |

**Cons**

- You set up and run the miner outside CashPilot. [Source](https://pool.kryptex.com/en/nexa), checked 2026-12-03.

**Pros**

- None found.

<a id="kryptex-tari-cuckaroo29"></a>

### Kryptex Pool (Tari Cuckaroo29)

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Tari Cuckaroo29)](guides/kryptex-tari-cuckaroo29.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The current pool lists payout limits. Paid transactions have not been independently verified. |
| Payout terms | Unknown | Kryptex quotes its pool fee and native payout minimum. Account withdrawal fees vary by method. |
| Account safety | Unknown | The pool connection documentation covers account setup. We did not compare suspension or recovery reports. |
| Fit with how CashPilot runs it | Fair | Kryptex documents direct pool connections. We did not verify each hosting company’s mining rules. |
| Traffic transparency | Unknown | Kryptex publishes its pool addresses and login formats. We did not audit miner traffic. |
| Privacy | Unknown | The pool connection guide describes account and wallet logins. Retention was outside this review. |
| Identity checks | Unknown | The pool accepts wallet or account login. We did not review identity checks across withdrawal methods. |
| Support | Unknown | The pool links a help centre. We did not test response times. |
| Earnings realism | Unknown | The pool provides a hashrate calculator. We have no measurements against its estimates. |
| Longevity | Unknown | The pool is listed as active. We did not check the operator’s financial health. |

**Cons**

- You set up and run the miner outside CashPilot. [Source](https://pool.kryptex.com/en/xtm-c29), checked 2026-12-03.

**Pros**

- None found.

<a id="nodle"></a>

### Nodle

**Grade F**, 1 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Nodle](guides/nodle.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | Two App Store reviewers report they cannot bridge or send NODL after the move to zkSync; two is below our user-reports threshold and we found no second source. |
| Payout terms | Unknown | Not documented on pages we read. |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own phone app, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | The app uses Bluetooth in the background; we did not review its privacy policy. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | Reviewers report unanswered messages; we could not confirm a pattern. |
| Earnings realism | Poor | One reviewer earned about $3 over three to four years |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- One reviewer reports about $3 earned over three to four years; others report daily earnings falling sharply. [Source](https://www.appbrain.com/app/nodle-cash-simple-earning-app/io.nodle.cash), checked 2026-11-04.
- CashPilot does not run Nodle: you use the provider's own phone app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/nodle.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="spide"></a>

### Spide

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Spide](guides/spide.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no user reports or payout proof. |
| Payout terms | Unknown | Our catalog lists crypto from $5; a third-party listing says Litecoin from $10. Not confirmed on Spide's own pages. |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own app only, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Spide calls itself a proxy network; it does not say who the buyers are. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No reports found. |
| Earnings realism | Unknown | Spide's homepage calculator shows an example of about $45 a month. We found no user reports or measured figures to compare it with. |
| Longevity | Unknown | We did not find the company behind Spide. |

**Cons**

- CashPilot does not run Spide: you use the provider's own app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/bandwidth/spide.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="theta-edge"></a>

### Theta Edge Node

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Theta Edge Node](guides/theta-edge.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no pattern of reports either way. |
| Payout terms | Unknown | Elite edge nodes need at least 10,000 TFUEL staked; we did not find the full payout terms. |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own desktop app, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Unknown | The only estimate we found is one forum post, below our user-reports threshold, and Theta's own pages give no per-node figure. |
| Longevity | Unknown | Not checked on a primary source. |

**Cons**

- CashPilot does not run Theta Edge: you use the provider's own desktop app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/theta-edge.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="titan"></a>

### Titan Network

**Grade F**, 1 of 20 points, 8 of 10 criteria unchecked, reviewed 2026-11-04. Setup guide: [Titan Network](guides/titan.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We found no pattern of user reports either way. |
| Payout terms | Unknown | Earlier reward rules locked 40% of daily rewards; those rules are marked replaced and we did not find the current ones. |
| Account safety | Unknown | No reports found. |
| Fit with how CashPilot runs it | Fair | Own app or extension, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not documented on pages we read. |
| Privacy | Unknown | Not reviewed. |
| Identity checks | Unknown | Not documented. |
| Support | Unknown | No pattern found. |
| Earnings realism | Poor | No task means no earnings, rewards in TNT |
| Longevity | Unknown | We did not confirm the company behind Titan. |

**Cons**

- Titan's own help says a running node does not guarantee earnings: with no task assigned it earns nothing, and rewards are in the TNT token. [Source](https://titannet.gitbook.io/titan-network-en/galileo-testnet/f.a.q./how-to-increase-node-rewards), checked 2026-11-04.
- CashPilot does not run Titan: you use the provider's own app or extension, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/titan.yml), checked 2026-11-04.

**Pros**

- None found.

<a id="wipter"></a>

### Wipter

**Grade F**, 1 of 20 points, 9 of 10 criteria unchecked, reviewed 2026-11-13. Setup guide: [Wipter](guides/wipter.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | We have not cashed out yet and did not review user reports. |
| Payout terms | Unknown | The $20 minimum and the methods are not checked against Wipter's own terms. |
| Account safety | Unknown | Not checked. |
| Fit with how CashPilot runs it | Fair | Own desktop and phone app, CashPilot cannot deploy or update it |
| Traffic transparency | Unknown | Not checked. |
| Privacy | Unknown | The client is closed source; we did not review its privacy policy. |
| Identity checks | Unknown | Not checked; we have not cashed out yet. |
| Support | Unknown | No ticket of our own and no reports checked. |
| Earnings realism | Unknown | The up to $1/GB claim is not checked against real earnings. |
| Longevity | Unknown | The operating company is not checked on a primary source. |

**Cons**

- CashPilot does not run Wipter: you use the provider's own desktop or phone app, so CashPilot cannot deploy or update it for you. Its terms were not checked for containers. [Source](https://github.com/GeiserX/CashPilot/blob/main/services/depin/wipter.yml), checked 2026-11-13.

**Pros**

- None found.

<a id="kryptex-tari-randomx"></a>

### Kryptex Pool (Tari RandomX)

**Grade F**, 0 of 20 points, 10 of 10 criteria unchecked, reviewed 2026-12-03. Setup guide: [Kryptex Pool (Tari RandomX)](guides/kryptex-tari-randomx.md).

| Criterion | Verdict | Note |
|---|---|---|
| Payout record | Unknown | The current pool lists payout limits. Paid transactions have not been independently verified. |
| Payout terms | Unknown | Kryptex quotes its pool fee and native payout minimum. Account withdrawal fees vary by method. |
| Account safety | Unknown | The pool connection documentation covers account setup. We did not compare suspension or recovery reports. |
| Fit with how CashPilot runs it | Unknown | Kryptex documents direct pool connections. We did not verify each hosting company’s mining rules. |
| Traffic transparency | Unknown | Kryptex publishes its pool addresses and login formats. We did not audit miner traffic. |
| Privacy | Unknown | The pool connection guide describes account and wallet logins. Retention was outside this review. |
| Identity checks | Unknown | The pool accepts wallet or account login. We did not review identity checks across withdrawal methods. |
| Support | Unknown | The pool links a help centre. We did not test response times. |
| Earnings realism | Unknown | The pool provides a hashrate calculator. We have no measurements against its estimates. |
| Longevity | Unknown | The pool is listed as active. We did not check the operator’s financial health. |

**Cons**

- None found.

**Pros**

- None found.

<!-- END GENERATED: ratings -->
