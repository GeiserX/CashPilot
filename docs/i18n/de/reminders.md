---
source_hash: 52ef696e0271
---
# Wartendes Geld: Erinnerungen, bevor du Einnahmen verlierst { #money-waiting-reminders-before-you-lose-earnings }

Manche Anbieter nehmen Geld zurück, das zu lange liegt. Ein Guthaben kann nach
Monaten ohne Aktivität verfallen. Ein Zeitfenster zum Abholen kann sich schließen. Ein Anbieter kann ein
Konto sperren, nicht mehr zahlen oder den Betrieb einstellen, während dein Guthaben noch dort liegt.
CashPilotClub liest bereits das meiste, was es braucht, um das kommen zu sehen. Das
Panel **Money waiting** (Wartendes Geld) auf dem Dashboard zeigt, was zu tun ist und bis wann, und
deine Benachrichtigungskanäle bekommen vor jeder Frist eine Push-Nachricht. Eine Erinnerung mit
festem Datum, etwa ein Zeitfenster zum Abholen, erscheint außerdem in der Glocke des Dashboards.

CashPilotClub holt oder zahlt nie etwas für dich ab oder aus. Jede Erinnerung verlinkt auf
die eigene Seite des Anbieters, und dort handelst du. Es gibt zwei Ausnahmen, beide
nur dort, wo die Bedingungen des Anbieters es erlauben, und beide beschrieben unter
[Tägliche Belohnungen](daily-rewards.md): eine Belohnung, die der Eigentümer über das Panel
Daily rewards (Tägliche Belohnungen) abholt, und eine Belohnung, die CashPilotClub von selbst abholt, nachdem der Eigentümer
das automatische Abholen für diesen Dienst eingeschaltet hat.

## Woran es dich erinnert { #what-it-reminds-you-about }

**Regeln aus den eigenen Bedingungen des Anbieters.** Jede Regel zitiert die Bedingungen oder
die Hilfeseite des Anbieters und das Datum, an dem sie zuletzt jemand gelesen hat. Der Link **Source** (Quelle) im
Menü **More** (Mehr) der Zeile öffnet sie.

| Dienst | Erinnerung | Wann |
|---|---|---|
| Grass | Hol deine Stage-2-USDC ab | Bis 21. Jan. 2027: Grass schließt das Abholen am 22. Jan. 2027 und behält, was nicht abgeholt wird. |
| MystNodes | Hol die Belohnungen des letzten Monats ab | Innerhalb von 30 Tagen nach jeder monatlichen Verteilung |
| Honeygain | Zahl dein Guthaben aus | 24 Monate, nachdem es erstmals $20 erreicht hat |
| Honeygain | Lass ein Gerät weiter teilen oder mach eine Auszahlung | 6 Monate nach der letzten Aktivität oder Auszahlung |
| Bitping | Zahl dein Guthaben aus | 12 Monate nach der letzten Auszahlung |
| Salad | Verdien ein paar Reward Points oder gib dein Guthaben aus | 12 Monate, nachdem das Guthaben zuletzt gewachsen ist. Wenn du einen Teil davon ausgibst, setzt das die Frist nicht zurück. |

**Auszahlung.** CashPilotClub sagt dir, wenn ein Guthaben die Mindestauszahlung des Anbieters
erreicht. Das gilt für jeden Dienst, von dem es erfasst, außer für Dienste, die
von sich aus auszahlen. Ein Guthaben muss außerdem mindestens $5 wert sein, damit ein Anbieter
mit 5 Cent Minimum nicht schon beim ersten Cent nervt. Ist die Mindestauszahlung des Anbieters
höher, gilt die des Anbieters. Kann CashPilotClub das Minimum oder das Guthaben nicht
umrechnen, zeigt es nichts an. Es rät nie, dass du auszahlen kannst.

**Ablauf von Zugangsdaten.** Du bekommst eine Push-Nachricht, bevor ein gespeichertes Token oder Cookie abläuft.
CashPilotClub verwendet das Ablaufdatum, das die Zugangsdaten selbst angeben. Geben sie
keines an, verwendet CashPilotClub die übliche Lebensdauer dieser Art von Zugangsdaten, gezählt
ab dem Tag, an dem du sie gespeichert hast. Eigentümer sehen das bereits unter **Needs attention** (Braucht Aufmerksamkeit),
mit einer Schaltfläche **Renew** (Erneuern), daher wiederholt das Panel es nicht. Nur Eigentümer bekommen
Erinnerungen zu Zugangsdaten von der API, genau wie bei der Prüfung der Zugangsdaten.
Zugangsdaten, die der Anbieter abgelehnt hat, stehen bereits in der Glocke und wurden bereits per Push gemeldet,
daher kommt keine weitere Push-Nachricht.

**Dein jährlicher Einkommensexport.** Vom 1. bis 31. Januar erhalten Eigentümer eine Erinnerung, den Einkommensexport für das vorherige Kalenderjahr herunterzuladen, wenn CashPilotClub für dieses Jahr Einkommen erfasst hat.
[Einkommensexport für die Steuer](income-export.md#the-yearly-reminder) erklärt, wann du ihn herunterladen solltest.

## Welche Dienste es abdeckt { #which-services-it-covers }

Eine Erinnerung gilt für einen Dienst, den du nutzt: einen bereitgestellten, einen, den du
in **Settings** (Einstellungen) als extern eingerichtet hast (das Speichern seiner Zugangsdaten erledigt das), oder eine App, die ein Telefon meldet. Ein Dienst, den du entfernt hast,
zählt weiter, solange er ein Guthaben hält, denn die Inaktivitätsfristen beginnen,
wenn er aufhört. Eigene Dienste und eingestellte Dienste bekommen keine Erinnerungen.

## In der Glocke { #in-the-bell }

Die Glocke zeigt zwei Arten von Erinnerungen:

- **Fristen.** Eine Katalogregel mit festem Datum, etwa das Abholen bei Grass,
  erscheint ab ihrer ersten Warnung, bis das Datum vorbei ist. Alle, die das
  Dashboard sehen können, sehen sie. **Done** (Erledigt) dort ist dasselbe wie **Done** in Money waiting:
  Es blendet die Erinnerung für den Haushalt aus. Snooze und **Mute** (Stummschalten) in Money
  waiting blenden sie auch in der Glocke aus.
- **Dein Einkommensexport.** Nur für Eigentümer, weil nur Eigentümer den Export
  herunterladen können. **Dismiss** (Verwerfen) blendet ihn bis zum nächsten Januar aus.

Aktivitätsfristen, monatliche Zeitfenster und Auszahlungen bleiben nur in Money waiting. Sie
sind für jede Installation anders und kommen oft wieder, daher würden sie die
Glocke füllen.

## Daten und „oder früher“ { #dates-and-or-earlier }

Die Aktivitätsfristen zählen ab dem, was CashPilotClub aufgezeichnet hat:

- dem letzten Mal, als das Guthaben gewachsen ist,
- der letzten Auszahlung,
- oder dem ersten Messwert auf oder über dem Minimum.

Manchmal hat die Frist vor dem ersten Messwert von CashPilotClub begonnen. Dann kann die echte
Frist früher enden, als CashPilotClub sehen kann, und die Zeile sagt
„bis 3. Okt. 2027 oder früher“.

CashPilotClub löscht die Einnahmenhistorie nach 400 Tagen, und die Frist bei Honeygain
läuft 730 Tage. Daher speichert CashPilotClub jeden Fristbeginn, sobald es ihn zum ersten Mal
sieht, und behält ihn, auch wenn die Historie dahinter weg ist. Eine Auszahlung setzt
die Frist zurück, außer wo der Anbieter nur Verdienen zählt. Salad ist so ein Fall: Eine
Auszahlung, die ein Guthaben übrig lässt, setzt seine 12 Monate nicht zurück.

Ein Anbieter sagt selten, zu welcher Uhrzeit oder in welcher Zeitzone ein Datum endet. Daher ist ein
festes Datum am Tag davor fällig, und die Warnungen zählen bis zu diesem Tag. Am
Datum selbst sagt die Erinnerung, dass es der letzte Tag ist und das Zeitfenster möglicherweise
schon geschlossen ist. Sie verschwindet am Tag danach, denn das Geld ist weg.
Eine überfällige Frist bleibt und sagt, dass der Anbieter das Geld möglicherweise
schon abgeschrieben hat. Sie bleibt, bis du sie als erledigt markierst oder stummschaltest oder bis eine Auszahlung
sie zurücksetzt.

## Was du mit einer Erinnerung tun kannst { #what-you-can-do-with-a-reminder }

Eigentümer und Bearbeiter sehen die Schaltflächen. Betrachter sehen nur die Erinnerungen. Nur Eigentümer
können auf eine Erinnerung zu Zugangsdaten reagieren.

- **Done** (Erledigt), oder **Requested** (Angefordert) bei einer Auszahlung, blendet diese Erinnerung aus. Ein monatliches
  Zeitfenster kommt nächsten Monat wieder. Eine Auszahlung kommt nach 14 Tagen einmal wieder, wenn
  das Guthaben noch da ist, und fragt, ob die Auszahlung angekommen ist. Das liegt
  innerhalb der 60-tägigen Reklamationsfrist, die die meisten Anbieter gewähren.
- **Snooze** (Später erinnern) blendet sie für einen Tag oder eine Woche aus und hält ihre Push-Nachrichten zurück. Ein Snooze läuft nie
  über die letzte Warnung vor einer Frist hinaus.
- **Mute** (Stummschalten), dann **This reminder** (Diese Erinnerung), schaltet eine Erinnerung stumm. **Mute**, dann
  **All** (Alle) und der Name des Dienstes, schaltet jede Erinnerung dieses Dienstes stumm. Ein
  Beispiel: Honeygain im JumpTask-Modus, bei dem ein gleichbleibendes Guthaben normal ist. Stummgeschaltete
  Erinnerungen stehen unten im Panel und unter **Settings** (Einstellungen) >
  **Notifications** (Benachrichtigungen), jeweils mit **Unmute** (Stummschaltung aufheben).

Auf einem Computer stehen alle Aktionen in einer Zeile unter der Erinnerung. Auf einem Telefon
wandern **Snooze** und **Mute** in **More** (Mehr). Unter der Erinnerung nennt ein Link
die Regel des Anbieters und ihre Website, zum Beispiel „Regeln zum Abholen auf
help.mystnodes.com, geprüft am 24. Nov. 2026“. Er öffnet die eigene Seite des Anbieters
mit der Regel, und das Datum sagt, wann wir sie zuletzt geprüft haben.

Der Haushalt teilt diese Entscheidungen. Markiert eine Person eine Erinnerung als erledigt, ist sie
für alle erledigt. Jede Entscheidung wird im Audit-Log mit dem Namen
der Person aufgezeichnet, die sie getroffen hat.

## Push-Nachrichten { #pushes }

Erinnerungen gehen an die Kanäle, die du für Warnungen eingestellt hast: ntfy, ein Webhook oder Telegram
([Konfiguration](configuration.md)). Ist kein Kanal eingestellt, ist das Panel der einzige
Ort, an dem sie erscheinen.

- Eine Push-Nachricht pro Warnung und eine am Fälligkeitstag. Grass zum Beispiel meldet sich 60,
  30, 7 und 1 Tag vor dem 21. Jan. 2027, seinem letzten sicheren Tag, dann am 21. Jan., dann
  am 22. Jan., dem Datum selbst, um zu sagen, dass das Abholen möglicherweise schon geschlossen ist. Eine
  Erinnerung, die zum ersten Mal 5 Tage vor ihrem Fälligkeitstag auftaucht, meldet sich einmal, mit 5 verbleibenden Tagen.
- Push-Nachrichten warten auf das Ende der Ruhezeit, die von 21:00 bis 09:00 läuft, sofern
  du sie nicht unter **Settings** (Einstellungen) > **Notifications** (Benachrichtigungen) änderst
  ([was jede Option bewirkt](configuration.md#notifications)). CashPilotClub verwendet die
  Zeitzone des ersten Eigentümers aus **Settings** (Einstellungen), dann die `TZ` des Containers, dann UTC.
  Bei der ersten Prüfung nach der Ruhezeit sendet CashPilotClub die aktuelle Warnung, sofern die Erinnerung noch aktiv ist. Endet die Ruhezeit erst nach Ablauf einer Frist mit festem Datum, entfernt CashPilotClub die Erinnerung, ohne die ausstehende Push-Nachricht zu senden.
- Sind mehr als 3 Push-Nachrichten auf einmal fällig, bekommst du stattdessen eine Zusammenfassung. Das
  passiert am Tag deines Upgrades, wenn jedes Guthaben über seinem Minimum
  gleichzeitig auftaucht.
- Eine Push-Nachricht enthält den Dienst, was zu tun ist, was du verlieren würdest, das Datum und den
  Link des Anbieters. Sie enthält nie ein Guthaben, eine Adresse, eine Geräte-ID oder einen
  Worker-Namen. ntfy-Topics können öffentlich sein.
- Webhook-Payloads enthalten `kind: "obligation"`, damit Home Assistant und ähnliche
  Werkzeuge sie weiterleiten können. Die jährliche Erinnerung zum Einkommensexport enthält
  `kind: "reminder"`.

## Für Mitwirkende am Katalog { #for-catalog-contributors }

Regeln stehen in der YAML-Datei jedes Dienstes, unter `obligations:`.
`services/_schema.yml` dokumentiert die Felder. Füge eine Regel nur hinzu, wenn die
eigenen Bedingungen oder Dokumente des Anbieters sie nennen und wenn CashPilotClub das Signal sehen kann,
von dem sie abhängt. Der Link einer Regel muss auf der eigenen Domain des Dienstes liegen, denn es gibt gefälschte
Seiten zum Abholen genau für diese Dienste. CI schlägt bei einer ungültigen Regel fehl, und
bei einer datierten Regel, die mehr als 30 Tage abgelaufen ist.
