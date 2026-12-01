---
source_hash: 8dce62a2140c
---
# Export des revenus pour les impôts { #income-export-for-taxes }

Ouvrez **Payouts** (Paiements), trouvez **Income for taxes** (Revenus pour les impôts), puis choisissez une période, une devise et un format. **This year** (Cette année) va jusqu'à aujourd'hui, et **Last year** (L'année dernière) couvre l'année civile précédente. Laissez les dates vides pour exporter tout l'historique disponible jusqu'à aujourd'hui. CashPilot utilise des dates UTC et inclut les deux bornes de la période.

**Format** (Format) propose trois choix :

- **CashPilot CSV (all rows)** (CSV CashPilot, toutes les lignes). Toutes les lignes gagnées, acquises et de paiement, avec les colonnes ci-dessous.
- **Koinly universal: payouts (cash basis)** (Koinly universel : paiements, comptabilité de trésorerie). Un fichier que Koinly importe tel quel. Il contient une ligne par paiement confirmé. Voir [Fichier Koinly](#koinly-file).
- **Koinly universal: earnings (accrual basis)** (Koinly universel : gains, comptabilité d'engagement). Le même format Koinly, avec les revenus gagnés et acquis additionnés par mois UTC terminé.

Cet export n'est pas un conseil fiscal. Il enregistre ce que CashPilot a vu. Les règles fiscales du pays où vous déclarez décident de ce que vous devez déclarer et à quel moment.

CashPilot supprime les relevés de gains 400 jours après leur enregistrement. Il conserve le dernier relevé plus ancien de chaque service, afin de pouvoir mesurer la hausse suivante. Le CSV utilise l'historique qui reste, donc une année passée peut ne contenir qu'une partie de ses revenus gagnés ou acquis.

## Le rappel annuel { #the-yearly-reminder }

Du 1er décembre au 31 janvier, CashPilot rappelle aux propriétaires de télécharger l’export. Le rappel apparaît dans la cloche du tableau de bord, avec un lien vers l’export et un lien vers cette page. Vos canaux de notification le reçoivent une fois en décembre et une fois en janvier, en dehors des heures calmes définies dans **Paramètres** > **Notifications**. Par défaut, les heures calmes vont de 21:00 à 09:00. Le rappel apparaît seulement si CashPilot dispose d’un relevé supérieur à zéro ou d’un paiement confirmé pour cette année.

- **En décembre**, il indique que l'année est sur le point de se clôturer. La plupart des pays imposent
  l'année civile, dont l'Espagne.
- **En janvier**, l'année est complète. C'est aussi le dernier mois où l'année entière
  est encore là : les relevés sont supprimés après 400 jours, donc les premiers jours de
  l'année commencent à disparaître début février. La déclaration intervient souvent plus tard, par
  exemple d'avril à juin en Espagne, donc téléchargez l'année en janvier et conservez le
  fichier.

**Dismiss** (Ignorer) en décembre le masque jusqu'au 1er janvier, où il apparaît une fois de plus pour
l'année complète. **Dismiss** (Ignorer) en janvier le masque jusqu'en décembre suivant.

## Choisir une méthode comptable { #choose-an-accounting-basis }

- **Comptabilité de trésorerie.** Utilisez les lignes de paiement. Elles enregistrent l'argent que le service a versé. CashPilot n'inclut que les paiements confirmés.
- **Comptabilité d'engagement.** Utilisez les lignes gagnées et acquises. Les lignes gagnées montrent un crédit que vous pouvez retirer selon les conditions du service. Les lignes acquises montrent un crédit impayé d'un pool, que le pool risque de ne jamais payer.

Utilisez une seule méthode pour un même revenu. Ajouter les lignes de paiement aux lignes gagnées et acquises peut compter deux fois le même argent. Vérifiez quelle méthode s'applique à votre déclaration.

## Colonnes du CSV { #csv-columns }

| Colonne | Signification |
|---|---|
| date | Jour UTC du relevé le plus récent ou du paiement. Un paiement utilise la date que vous avez saisie ou le jour où CashPilot l'a détecté. |
| period_start | Jour UTC du relevé précédent pour ce service et cette source. Vide pour les paiements. Un écart entre deux relevés signifie que le montant couvre tout l'intervalle. |
| kind | earned, accrued ou payout. |
| service | Identifiant du service dans CashPilot. |
| coin | Code de la devise ou du jeton tel que CashPilot l'a enregistré. |
| amount | Montant dans cette devise ou ce jeton. |
| usd_rate | Nombre de dollars américains par unité de coin. |
| usd_value | Montant valorisé en dollars américains. |
| local_currency | Monnaie fiat que vous avez choisie pour l'export. |
| local_rate | Unités de la devise choisie par dollar américain. |
| local_value | Montant valorisé dans la devise choisie. |
| method | Méthode de paiement, si elle a été enregistrée. |

Une valorisation vide signifie que le taux n'était pas disponible. Le montant d'origine reste présent. CashPilot ignore les points internes, comme les points Grass, dans les relevés de gains. Le premier relevé de chaque source fournit un solde d'ouverture. Les lignes suivantes enregistrent les hausses, donc le CSV peut commencer après le relevé le plus ancien de la période choisie.

Si plusieurs sources lisent le même compte, le CSV peut compter ce revenu plusieurs fois.

Le taux en USD vient du relevé le plus récent ou de l'enregistrement du paiement. Quand CashPilot complète après coup le prix d'un relevé, il utilise le prix de CoinGecko à 00:00 UTC ce jour-là. CashPilot utilise le taux de référence de la BCE le plus récent publié le jour de la ligne ou avant pour convertir les USD dans la devise choisie. Cela couvre les week-ends, les jours fériés et les jours où la BCE n'a pas encore publié son taux. [Taux quotidiens de Frankfurter](https://frankfurter.dev/v1/)

Frankfurter propose ces devises pour l'export. [Devises prises en charge](https://api.frankfurter.dev/v1/currencies)

- AUD, BRL, CAD, CHF, CNY, CZK, DKK, EUR, GBP, HKD, HUF, IDR, ILS, INR et ISK.
- JPY, KRW, MXN, MYR, NOK, NZD, PHP, PLN, RON, SEK, SGD, THB, TRY, USD et ZAR.

Choisissez USD si votre devise ne figure pas dans cette liste ou si Frankfurter n'est pas disponible.

## Fichier Koinly { #koinly-file }

Les deux formats Koinly utilisent le modèle Universal de Koinly. Koinly lit les colonnes par leur nom. [Modèle Universal de Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency,Fee Amount,Fee Currency,Net Worth Amount,Net Worth Currency,Tag,Description,TxHash
2025-11-17 12:00:00,,,8,MYST,,,1.84,EUR,other income,CashPilot: mysterium payout via crypto,
2025-11-18 12:00:00,,,12.5,USD,,,11.5,EUR,other income,CashPilot: honeygain payout via paypal,
2025-12-01 12:00:00,,,0.0001,BTC,,,,,mining,CashPilot: ocean payout via wallet,
```

L'exemple utilise des montants inventés.

| Colonne | Ce que CashPilot écrit |
|---|---|
| Date | Heure UTC au format YYYY-MM-DD HH:mm:ss. Un paiement conserve l'heure enregistrée. Un paiement que vous avez saisi à la main indique 12:00:00. Une ligne mensuelle de gains utilise le dernier jour de son mois à 00:00:00. |
| Sent Amount, Sent Currency | Vides. Un revenu est un dépôt, donc seul le côté Received est rempli. |
| Received Amount, Received Currency | Le montant, et le coin tel que CashPilot l'a enregistré. |
| Fee Amount, Fee Currency | Vides. CashPilot n'enregistre pas les frais. |
| Net Worth Amount, Net Worth Currency | La valeur dans la devise que vous avez choisie. Si ce taux manque, la valeur est en USD. Les deux sont vides quand le coin n'avait pas de prix, et Koinly utilise alors son propre prix. Une ligne mensuelle n'a une valeur que si chaque relevé qu'elle contient a une valeur dans la même devise. |
| Tag | mining pour les services de minage, reward pour les services DePIN, et other income pour les services de bande passante, de stockage et de calcul. Koinly compte les trois comme des revenus. |
| Description | CashPilot, l'identifiant du service, et la méthode de paiement ou le mois que couvre la ligne, de son premier à son dernier jour. |
| TxHash | Vide. CashPilot n'enregistre pas les hachages de transaction. |

Koinly fixe le prix d'un rapport fiscal selon le nombre de transactions dans une année fiscale : jusqu'à 100, 1 000, 3 000 ou 10 000. [Formules fiscales de Koinly](https://support.koinly.io/en/articles/9856841-tax-plans) Les relevés de gains arrivent environ une fois par jour pour chaque service, donc une ligne par relevé donne environ 3 650 lignes par an pour 10 services. C'est pourquoi le fichier d'engagement contient une ligne par mois, service, coin et type : environ 120 lignes par an pour 10 services. Chaque relevé reçoit la valeur de son propre jour avant que CashPilot l'ajoute au mois. Quand chaque relevé a une valeur, la valeur totale du mois est donc la même que dans le CSV CashPilot. La contrepartie est la date : Koinly voit les coins arriver le dernier jour du mois. Utilisez le CSV CashPilot si vous devez déclarer chaque encaissement à son propre jour.

Le fichier d'engagement ne contient que des mois UTC entiers et terminés, donc une ligne mensuelle reste normalement identique après son import :

- La période s'aligne sur les limites des mois. Le début recule au 1er de son mois, et la fin avance au dernier jour de son mois.
- Le mois en cours est exclu jusqu'à sa fin, car le relevé du jour change encore. Exportez de nouveau une fois le mois terminé pour l'ajouter.
- Un mois est aussi exclu si la suppression à 400 jours peut retirer l'un de ses relevés. **Income for taxes** (Revenus pour les impôts) indique quels mois le fichier contient avant que vous le téléchargiez.
- Un export ultérieur répète la date, le coin et le montant de chaque ligne, donc Koinly l'ignore comme doublon. [Détection des doublons de Koinly](https://support.koinly.io/en/articles/9789363-how-duplicate-detection-works-in-koinly) Un Net Worth vide peut recevoir une valeur plus tard, quand CashPilot complète un prix manquant. Koinly conserve la ligne que vous avez importée en premier.
- Un mois terminé peut encore changer. Quand vous associez CashPilot Desktop, il envoie des relevés antérieurs, et CashPilot peut compléter un prix manquant plus tard. Après avoir associé un client, ou quand le total d'un mois diffère de celui de Koinly, téléchargez d'abord le nouvel export et vérifiez qu'il contient toujours ce mois (les mois plus anciens que la durée de conservation sont exclus). Supprimez ensuite définitivement les lignes CashPilot de ce mois dans Koinly avant d'importer le nouveau fichier. Une suppression normale ne fait que barrer une ligne. Koinly ignore alors la même ligne du nouveau fichier comme doublon, et ce revenu manque. [Koinly : supprimer et supprimer définitivement des transactions](https://support.koinly.io/en/articles/9650438-deleting-and-permanently-deleting-transactions)

Si la période ne contient aucun mois terminé, CashPilot refuse l'export et explique pourquoi.

Le fichier de trésorerie contient une ligne par paiement confirmé. Les paiements sont généralement bien moins nombreux que les relevés, donc la comptabilité de trésorerie garde le nombre de transactions au plus bas. Utilisez-la si votre déclaration le permet.

Si vous recréez un paiement déjà importé dont la ligne Koinly a été supprimée définitivement, importez de nouveau ce paiement depuis le nouvel export. Sinon, comparez les lignes entières, y compris les colonnes Description et Tag. Si elles sont identiques, conservez ou restaurez la ligne d’origine. Si elles diffèrent, vérifiez que le nouvel export contient le paiement corrigé. Supprimez ensuite définitivement l’ancienne ligne dans Koinly avant d’importer le paiement corrigé. Une suppression simple peut bloquer le nouvel import si seule la valorisation change.

Chaque fichier Koinly suit une seule méthode comptable. Le fichier de trésorerie contient les paiements et le fichier d’engagement contient les revenus gagnés ou courus. N’importez pas les deux fichiers dans le même compte Koinly. Si plusieurs sources lisent le même compte chez un fournisseur, vérifiez que le fichier d’engagement ne comptabilise pas certains revenus deux fois.

Avant d’importer le fichier de trésorerie, utilisez l’identifiant du service dans la colonne Description pour repérer les paiements reçus par les portefeuilles que Koinly synchronise déjà. Associez chaque paiement à un dépôt synchronisé distinct. Comparez la date et l’heure en UTC, la devise et le montant. Si la correspondance est incertaine, si Koinly affiche un transfert ou si le montant déposé diffère, gardez la ligne CSV et rapprochez les transactions avant l’import.

Si le CSV indique un Net Worth Amount pour un paiement correspondant, comparez ce montant et sa devise à la valeur du dépôt synchronisé. Si la valeur du dépôt est différente ou manquante et que vous souhaitez utiliser celle du CSV, saisissez la valeur totale du dépôt dans la devise indiquée dans le CSV. [Définir la valeur dans Koinly](https://support.koinly.io/en/articles/9490067-market-prices-for-xyz-are-missing)

Avant de retirer une ligne correspondante du CSV, ajoutez un tag au dépôt synchronisé dans Koinly et vérifiez qu’il apparaît comme revenu. Retirez ensuite uniquement les lignes correspondantes du CSV. Si vous avez déjà importé ce paiement dans Koinly, supprimez-y la ligne CashPilot en double.

Koinly peut refuser un tag sur un dépôt en monnaie fiat, comme un paiement en USD vers PayPal. Il ne compte alors pas cette ligne comme revenu. Vérifiez le rapport de revenus de Koinly, et reprenez les revenus en monnaie fiat du CSV CashPilot si Koinly les omet.

Importez le fichier dans un portefeuille Koinly en tant que fichier CSV personnalisé. Pas encore de compte Koinly ? Vous pouvez vous inscrire via le [lien de parrainage](https://koinly.io/?via=FFF185D5) de CashPilot (cela ne vous coûte rien ; Koinly verse une commission au projet sur les formules payantes) ou aller directement sur [koinly.io](https://koinly.io).

## Importer dans un autre outil { #import-into-another-tool }

Convertissez le CSV au format de l'outil avant de l'importer. Choisissez d'abord les lignes qui correspondent à votre méthode comptable. Ignorez les lignes de paiement d'un portefeuille que l'outil synchronise déjà.

### rotki { #rotki }

Utilisez Generic Events avec ces en-têtes.

```csv
Type,Location,Currency,Amount,Fee,Fee Currency,Description,Timestamp
```

Mettez Type sur Income et Location sur external. rotki accepte aussi Deposit, Withdrawal, Loss, Spend et Staking quand ces types décrivent un événement. Associez coin à Currency, amount à Amount et service à Description. Utilisez l'identifiant d'actif de rotki là où il diffère du code de coin. Convertissez date en horodatage Unix UTC en millisecondes. Laissez les deux champs de frais vides. [Generic Events de rotki](https://docs.rotki.com/usage-guides/history/import-data#rotki-generic-events-import)

### Koinly { #koinly }

Choisissez un format Koinly dans **Format** (Format). Voir [Fichier Koinly](#koinly-file). Pour associer plutôt le CSV CashPilot à la main, utilisez les colonnes obligatoires du modèle Universal.

```csv
Date,Sent Amount,Sent Currency,Received Amount,Received Currency
```

Formatez Date en YYYY-MM-DD HH:mm:ss en UTC. Remplissez Received Amount à partir de amount et Received Currency à partir de coin. Laissez les deux champs Sent vides. Pour les valeurs connues, associez local_value et local_currency aux colonnes facultatives Net Worth Amount et Net Worth Currency. Utilisez la colonne Tag pour mining ou reward selon le cas. Description et TxHash sont facultatifs. [Modèle Universal de Koinly](https://support.koinly.io/en/articles/9489976-how-to-create-a-custom-csv-file-with-your-data)

Pas encore de compte Koinly ? Vous pouvez vous inscrire via le [lien de parrainage](https://koinly.io/?via=FFF185D5) de CashPilot (cela ne vous coûte rien ; Koinly verse une commission au projet sur les formules payantes) ou aller directement sur [koinly.io](https://koinly.io).

### CoinTracking { #cointracking }

Convertissez les lignes de revenus au format CSV standard de CoinTracking. Le Custom Importer exige des champs de transaction des deux côtés, et une ligne de revenu n'a qu'un côté achat. [Exigences du Custom Importer de CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000032507)

```csv
"Type","Buy Amount","Buy Currency","Sell Amount","Sell Currency","Fee","Fee Currency","Exchange","Trade-Group","Comment","Date"
"Income","8","MYST","","","","","","","mysterium","17.11.2025 00:00:00"
```

Mettez Type sur Income ou Mining selon le cas. Associez amount à Buy Amount, coin à Buy Currency et service à Comment. Laissez les champs Sell vides. Formatez Date en DD.MM.YYYY HH:MM:SS. L'export fournit le jour UTC, donc utilisez 00:00:00 pour l'heure. Utilisez les libellés de type correspondant à la langue de votre compte. [Format CSV standard de CoinTracking](https://cointracking.freshdesk.com/en/support/solutions/articles/29000038366-how-can-i-import-2gether-csv-data-into-cointracking-)

Pas encore de compte CoinTracking ? Ce lien d'inscription vous donne 10 % de réduction sur chaque formule payante : https://cointracking.info?ref=G962413. C'est un lien de parrainage. CoinTracking verse au projet CashPilot 20 % de ce que vous payez, et cela ne vous coûte pas plus cher.
