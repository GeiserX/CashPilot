# Daily rewards: claim what a provider gives only on request

Some providers give a reward only to someone who comes back and takes it: a
prize pot once a day, a check-in, a monthly pool. Nobody pays it to you if you
forget. The **Daily rewards** panel on the dashboard lists each such reward for
the services you use, and says whether one is waiting now.

## What CashPilotClub does, and what it does not

Most providers' terms allow only their own site or app to use your account.
For those, CashPilotClub does not claim anything. **Claim** opens the
provider's own page in a new tab, and you claim it there. Then press
**I claimed it**, or **Not today** to stop the reminder until the next reward.
CashPilotClub never reads or fills in that page, and never solves a captcha.

Only where the provider's terms do not forbid other access, and CashPilotClub
has code for that provider, does the owner's **Claim** button claim the reward
with the login saved in Settings. Today that is MystNodes alone. This uses the
owner's login and moves the owner's money, so only the owner can press it. A
writer sees the provider's page instead.

The service's detail window shows the reward, how to claim it, and why
CashPilotClub will or will not claim it for you. When the terms forbid it, or
do not clearly allow it, you see the provider's own words and a link to them.

## The rewards in the catalog

The catalog records the reward in each service's `daily_reward` block
(`services/_schema.yml`). Someone read each provider's terms on the date shown.

| Service | Reward | How often | Claim | CashPilotClub may claim it for you? |
|---|---|---|---|---|
| [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014) | Lucky Pot | Once a day | Opens the dashboard | No: the terms forbid any access method the provider did not set up |
| [MystNodes](https://mystnodes.co/?referral_code=do7v7YOoBBpbOstKQovX2pUvZYKia4ZhH3QIdNtE) | Monthly reward pool | Once a month | The owner's Claim claims it with the saved login | Yes: the terms do not forbid it |
| [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ) | Daily gift | Every 24 hours | Opens the bonus page | No: the terms do not clearly allow it |
| [Teneo](https://hub.teneo.pro/signup?ref=PSA3BHPJ) | Claim and Boost | Every 8 hours | In the Teneo app | No: the terms forbid it |
| [UpRock](https://link.uprock.com/i/33e8492e) | Daily check-in | Every 24 hours | In the UpRock app | No: the terms forbid scripts and bots |
| [Nodepay](https://nodepay.ai/ref/0wzzyznen64j9zx) | Daily check-in | Once a day | In the Nodepay app | No: the terms do not clearly allow it |
| [Clore.ai](https://clore.ai/register?ref_id=hq5z8kvc) | Proof of Holding | Every 7 days | Opens the Proof of Holding page | No: the terms do not clearly allow it |

A service with `exists: false` was checked and has no reward you must claim.
A service with no block was not checked yet.

## When a reward is due

- **Once a day** resets at 00:00 UTC. **Once a month** resets on the 1st, UTC.
- **Every N hours** counts from your last claim.
- **I claimed it** and **Not today** both close the reward until the next one.
  Opening the provider's page does not: the row then asks "Did you get it?".
- For MystNodes, CashPilotClub asks the provider whether a reward waits. An
  answer older than 6 hours is not trusted, and the row says **Unknown** until
  the owner presses **Check now** or **Claim**.
- A MystNodes claim counts only when MystNodes answers with the transfer, or
  says right after that the reward is claimed. Any other answer is logged as an
  error, and the reward stays due.
- After a failed call (an error, a refused login, a captcha or "too many
  requests"), CashPilotClub waits at least 5 minutes before it asks MystNodes
  again. When MystNodes says how long to wait, CashPilotClub waits that long,
  even past 24 hours, up to 31 days.
- A claim, a skip and the provider's answer count for the account they were
  made with. When you save another account's login in Settings, its reward
  shows as not checked yet, and a claim made for the old account does not
  close it. A new password for the same account changes nothing.

A claim also closes the matching claim reminder in
[Money waiting](reminders.md).

## Auto-claim

Auto-claim lets CashPilotClub claim a reward for you when it is due. It is off
by default, and only the owner can turn it on. It is offered only where the
claim button already claims with the saved login: today that is MystNodes
alone. For every other service the switch is off and greyed out, with the
reason under it.

Turn it on in the service's detail window, under **Daily reward**.
CashPilotClub asks once before it goes on. The question says that it will sign
in with your saved login, claim at most once per reward period, and that the
provider's terms do not forbid this but do not mention it either. Turning it
off asks nothing.

Every 30 minutes CashPilotClub looks at each service with auto-claim on:

1. When the service is paused, or its next try has not come yet, it does
   nothing.
2. When the reward for this period was already claimed or skipped, it does not
   claim again. It waits for the next period.
3. It asks the provider whether a reward waits. When none waits, it asks again
   in about 6 hours.
4. When one waits, it claims once. After a claim it waits for the next period,
   plus a random delay of 15 minutes to 6 hours.

CashPilotClub claims for one service at a time, and the button and the job
never run at the same time. The random delays mean installs do not all claim
at the same second.

### When it stops and needs you

- **Too many requests or an error:** it waits and tries again, 30 minutes
  after the first failure, then 1 hour, 2 hours and so on, at most 24 hours.
  When the provider says how long to wait, it waits that long, even past 24
  hours, up to 31 days.
- **A captcha:** it stops. It never solves a captcha and never tries again by
  itself. Claim the reward yourself on the provider's page, then press
  **Resume**.
- **A refused login:** it stops. Fix the login in Settings, then press
  **Resume**.
- **Three failed claims in one period:** it stops. Every claim request
  counts, the one sent again after a renewed sign-in too. Claim it yourself,
  then press **Resume**.

The row then says **Needs you** and why. **Resume** (owner only) clears the
pause, and the next try comes within 30 minutes. When the provider asked
CashPilotClub to wait, the next try comes after that wait ends. A paused
service also refuses the **Claim** button until you press **Resume**.

When the provider's terms change, CashPilotClub stops supporting the provider,
or the saved login is removed or changed to another account, auto-claim turns
itself off. A login change takes effect when you save it in Settings, before
the next try. A new password for the same account keeps auto-claim on. The
log shows "Auto-claim turned off". Turning it on again needs your yes again.

### Notifications

CashPilotClub sends a notification when auto-claim claims a reward, and when it
stops and needs you. The notification names the service and, when it stopped,
the provider's claim page. It never shows the amount or the provider's answer.
These notifications follow the **Money waiting reminders** choice in Settings >
Notifications. As with the other reminders, quiet hours make them wait: they go
out at the first check after quiet hours end. When no notification target
takes one, CashPilotClub sends it again at the next check. While auto-claim is
stopped, the notification bell lists it for the owner until you press
**Resume**.

## The claim log

Each service keeps a log: the time, who or what claimed (the Claim button,
you, or CashPilotClub), the result, and the amount when the provider states
it. The detail window shows the last 10 entries.
`GET /api/claims/{slug}/log` returns them. The log holds result codes only,
never the provider's own messages, wallet addresses or transaction hashes. It
is kept as long as the earnings history.

| Result | Meaning |
|---|---|
| Claimed | The reward was claimed |
| Skipped | You pressed Not today |
| Page opened | The provider's page was opened from CashPilotClub |
| Nothing to claim | The provider said no reward waits |
| Captcha, needs you | The provider asked for a check only a person can do. CashPilotClub stopped |
| Too many requests | The provider asked CashPilotClub to slow down |
| Login refused | The saved login did not work. Update it in Settings |
| Error | Anything else |
| Auto-claim turned off | The service is no longer offered for auto-claim, so CashPilotClub turned it off |

## API

| Method | Path | Who | What |
|---|---|---|---|
| `GET` | `/api/claims` | Any signed-in user | The rewards of the services in use, with whether each is due |
| `GET` | `/api/claims/{slug}/log?limit=50` | Any signed-in user | The claim log |
| `POST` | `/api/claims/{slug}/claim` | Writer, or owner for a claim CashPilotClub makes | Opens or claims |
| `POST` | `/api/claims/{slug}/mark` | Writer | Body `{"result": "claimed"}` or `{"result": "skipped"}`. Refused for a reward CashPilotClub claims itself |
| `POST` | `/api/claims/{slug}/check` | Owner | Asks the provider whether a reward waits (at most once in 5 minutes, and not while a failed call holds it off) |
| `PUT` | `/api/claims/{slug}/auto` | Owner | Body `{"enabled": true}` or `{"enabled": false}`. Turns auto-claim on or off. 409 with the reason when it is not offered |
| `POST` | `/api/claims/{slug}/resume` | Owner | Clears a pause (captcha, refused login, failed claims). 409 when it is not paused |
