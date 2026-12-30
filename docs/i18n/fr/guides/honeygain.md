---
source_hash: 208d9e3c84a2
---
# Honeygain { #honeygain }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

> **Avertissement : Honeygain peut suspendre votre compte et supprimer votre solde.** Son [centre d’aide](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) indique qu’un système automatisé suspend les comptes, que Honeygain ne précise pas quelle activité en est la cause et que les crédits sont supprimés. En novembre et décembre 2026, trois auteurs d’avis sur [Trustpilot](https://www.trustpilot.com/review/honeygain.com) ont signalé une suspension ou un blocage au moment de retirer leurs fonds. Honeygain a bloqué notre propre compte sans préavis le 22 décembre 2026, et [notre recours](../research/our-payouts.md#honeygain-account-suspension) était encore ouvert le 25 décembre. Nos trois paiements précédents sont bien arrivés.
>
> **Notre avis :** nous ne recommandons pas Honeygain. Nous pensons qu’un humain devrait examiner un dossier avant qu’un compte et son solde ne soient perdus. Si vous l’utilisez malgré tout, faites tourner un seul appareil par adresse IP, n’utilisez ni VPN ni proxy, et retirez dès que vous atteignez le minimum. Voir [Si votre compte est suspendu](#if-your-account-is-suspended).

## Description { #description }

Partagez votre bande passante internet inutilisée et gagnez un revenu passif. Honeygain fait transiter par votre connexion du trafic de veille web, de diffusion de contenu et d’études de marché. Honeygain peut suspendre un compte automatiquement et supprimer les crédits qu’il contient. Lisez le guide avant de vous inscrire.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Retrait minimum | 20 $ (mode Honeygain / PayPal) ; 0,50 $ via JumpTask (1 $ pour le premier paiement) |
| Fréquence des paiements | Sur demande |
| Moyens de paiement | PayPal, carte cadeau, crypto |

> Varie selon le lieu. Les IP américaines et européennes rapportent davantage. Maximum de 10 appareils par compte.

## Retirer ses gains { #cashing-out }

Deux modes avec des minimums distincts. En mode Honeygain, le minimum est de 20 $ (20 000 crédits), payés sur PayPal via Tipalti (environ 15 % de frais) ou transférés vers JumpTask. En mode JumpTask, les gains s’accumulent en crédits JumpTask à taux fixe (1 000 crédits = 1,00 $) sans frais de transfert Honeygain et se retirent via GIFQ (`redeem.gifq.com`) en cartes cadeaux, portefeuilles prépayés ou crypto (Bitcoin, Ethereum, Tron, USDC) dès 0,50 $ (1 $ pour le premier paiement ; certaines options fixent un minimum plus élevé). Une demande de paiement Honeygain nécessite un code à six chiffres envoyé par e-mail. Le premier paiement PayPal reste « waiting for details » (en attente des coordonnées) jusqu’à ce que vous vous inscriviez sur Tipalti depuis le lien reçu par e-mail. Ce lien ne fonctionne qu’une fois : ouvrez-le donc lorsque vous pouvez terminer la procédure d’une traite et que vous avez votre téléphone à portée de main. Après la définition d’un mot de passe, Tipalti vous fait confirmer un numéro de mobile par SMS (les codes expirent au bout de quelques minutes), puis demande vos nom, adresse, pays et date de naissance, ainsi que votre adresse PayPal. Tipalti facture 2,02 $ par paiement ; choisissez USD pour éviter ses frais de conversion de devise de 1,9 à 3 %. Le paiement suit sous deux jours ouvrés. Le solde quitte votre compte dès votre demande, même si le paiement reste en attente chez Tipalti. Chaque connexion ultérieure à Tipalti envoie un nouveau code par SMS, sauf si vous cochez l’option permettant de mémoriser l’appareil pendant 30 jours. En octobre 2026, Tipalti n’a demandé aucun formulaire fiscal à un bénéficiaire en Espagne.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Oui |
| Appareils par IP | 1 |
| Appareils par compte | 10 |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, macOS, Linux, Android |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [Honeygain](https://dashboard.honeygain.com/ref/SERGIB4014).

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir vos identifiants { #2-get-your-credentials }

Le conteneur se connecte avec l’e-mail et le mot de passe de votre compte Honeygain. Le collecteur de gains de CashPilotClub utilise les deux mêmes identifiants, sous **Settings → Earnings collection** (Paramètres → Collecte des gains).

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilotclub }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **Honeygain**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Saisissez votre e-mail et votre mot de passe, puis cliquez sur **Deploy Honeygain** (Déployer Honeygain).

## Lorsqu’une copie cesse de recevoir du travail { #when-one-copy-stops-getting-work }

Une copie de Honeygain peut rester connectée et ne recevoir presque aucun trafic pendant plusieurs jours, tandis que vos autres copies continuent de fonctionner. Son conteneur tourne, son journal semble normal et votre solde continue d’augmenter grâce aux autres copies, si bien que rien d’autre ne le signale.

Si vous exécutez au moins deux copies, CashPilotClub compare le trafic envoyé par chacune. Lorsqu’une copie envoie moins de 5 % de la médiane des autres copies pendant 12 heures consécutives, CashPilotClub vous alerte dans la cloche et vos notifications. La médiane doit également atteindre au moins 10 Mo par heure pendant chacune de ces heures, afin qu’une période calme pour toutes les copies ne déclenche aucune alerte. L’alerte disparaît lorsque la copie transporte à nouveau du trafic. CashPilotClub ne redémarre pas la copie de lui-même. Examinez ses journaux et redémarrez-la depuis le tableau de bord si le blocage persiste.

## Si votre compte est suspendu { #if-your-account-is-suspended }

Honeygain accepte les recours. Sa [page sur les suspensions](https://support.honeygain.com/hc/en-us/articles/30688493199516-Why-was-my-account-suspended) renvoie vers le formulaire et indique que chaque recours est examiné au cas par cas.

Si vous êtes dans l’Union européenne, le [RGPD](https://eur-lex.europa.eu/eli/reg/2016/679/oj) vous donne aussi des droits que vous pouvez exercer par écrit :

- **Article 15** vous permet de demander une copie des données personnelles qu’une entreprise détient sur vous. Si l’article 22 s’applique à la décision, cela inclut aussi des informations utiles sur la logique sous-jacente.
- **Article 22** couvre les décisions fondées exclusivement sur un traitement automatisé qui produisent des effets juridiques vous concernant ou vous affectent de manière significative de façon similaire. Il comporte des exceptions, par exemple lorsqu’un contrat exige la décision. Dans ce cas, vous pouvez tout de même demander l’intervention d’une personne, exprimer votre point de vue et contester la décision.

Savoir si un compte suspendu relève d’une telle décision dépend du cas. Nous n’avons connaissance d’aucune autorité ayant statué sur les suspensions de Honeygain. La [politique de confidentialité](https://www.honeygain.com/privacy-policy/) de Honeygain indique qu’elle ne prend pas de décisions produisant des effets juridiques fondées exclusivement sur un traitement automatisé, et que l’activité signalée par ses algorithmes fait l’objet d’un examen humain. Son centre d’aide indique que le système suspend le compte automatiquement. Nous avons vérifié les deux pages le 25 décembre 2026.

## Configuration Docker { #docker-configuration }

- **Image :** `honeygain/honeygain`
- **Plateformes :** linux/amd64, linux/arm64, linux/arm/v7

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Oui | Non | L’e-mail de votre compte Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Oui | Oui | Le mot de passe de votre compte Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | Non | Non | Nom affiché dans votre tableau de bord Honeygain (par défaut : `cashpilot-{hostname}`) |
