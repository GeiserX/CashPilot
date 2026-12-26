# Noderr Micronodes

> **Category:** DePIN | **Status:** Dropped
>
> CashPilotClub no longer offers Noderr Micronodes. The catalog hides it since December 2026.

## Why we dropped it

Noderr's website says that an Android phone set up as a full node runs "automation tasks". It does not explain what those tasks can do.

We dropped the service after a static analysis of the Android app, version 2.6.1 (`com.noderr.micronode`). Static analysis reads the code of an app without running it. The app contains code for these functions, and tasks sent by Noderr's server can start them:

- automated creation of email, GitHub and Telegram accounts
- reading Google verification codes from SMS messages
- sending Telegram messages in bulk
- silent installs of other apps
- avoiding detection

We do not know whether Noderr sends such tasks to users. We looked only at the Android app, not at the Windows, Mac, Linux or browser clients.

## If you already use it

CashPilotClub only listed Noderr. It never deployed it, ran it or read its balance, so there is no container to remove. Anything that you recorded for it in CashPilotClub stays in your history.

CashPilotClub does not change anything on your devices. To stop using Noderr:

1. If you want to keep the node wallet, back it up in the Noderr client first. The wallet exists only on the device, and it is lost when you remove the client without a backup.
2. On Android, turn off the app's Accessibility access and wireless debugging if you turned them on for a full node.
3. Uninstall the app, the desktop client or the browser extension.

## What to run instead

See [every live service](index.md).
