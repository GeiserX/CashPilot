---
source_hash: f6f89c71889f
---
# Honeygain { #honeygain }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [honeygain.com](https://dashboard.honeygain.com/ref/SERGIB4014)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

Partagez votre bande passante internet inutilisée et gagnez un revenu passif. Honeygain fait transiter par votre connexion du trafic de veille web, de diffusion de contenu et d’études de marché. C’est l’une des plateformes de partage de bande passante les plus établies, avec plus de 12 millions d’utilisateurs et plus d’un million de paiements effectués.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Fourchette mensuelle | 0 à 5 $ (estimation) |
| Par | appareil |
| Retrait minimum | 20 $ |
| Fréquence des paiements | Sur demande |
| Moyens de paiement | PayPal, crypto |

> Varie selon le lieu. Les IP américaines et européennes rapportent davantage. Maximum de 10 appareils par compte.

## Retirer ses gains { #cashing-out }

Minimum de 20 $ (20 000 crédits). Deux options : PayPal via Tipalti, avec environ 15 % de frais, ou des crédits JumpTask sans frais, versés dans un portefeuille JumpTask. Une demande nécessite un code à six chiffres envoyé par e-mail. Le premier paiement PayPal reste « waiting for details » (en attente des coordonnées) jusqu’à ce que vous vous inscriviez sur Tipalti depuis le lien reçu par e-mail. Ce lien ne fonctionne qu’une fois : ouvrez-le donc lorsque vous pouvez terminer la procédure d’une traite et que vous avez votre téléphone à portée de main. Après la définition d’un mot de passe, Tipalti vous fait confirmer un numéro de mobile par SMS (les codes expirent au bout de quelques minutes), puis demande vos nom, adresse, pays et date de naissance, ainsi que votre adresse PayPal. Tipalti facture 2,02 $ par paiement ; choisissez USD pour éviter ses frais de conversion de devise de 1,9 à 3 %. Le paiement suit sous deux jours ouvrés. Le solde quitte votre compte dès votre demande, même si le paiement reste en attente chez Tipalti. Chaque connexion ultérieure à Tipalti envoie un nouveau code par SMS, sauf si vous cochez l’option permettant de mémoriser l’appareil pendant 30 jours. En octobre 2026, Tipalti n’a demandé aucun formulaire fiscal à un bénéficiaire en Espagne.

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

Le conteneur se connecte avec l’e-mail et le mot de passe que vous utilisez sur dashboard.honeygain.com. Le collecteur de gains de CashPilotClub utilise les deux mêmes identifiants, sous **Settings → Earnings collection** (Paramètres → Collecte des gains).

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilot }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **Honeygain**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Saisissez votre e-mail et votre mot de passe, puis cliquez sur **Deploy Honeygain** (Déployer Honeygain).

## Lorsqu’une copie cesse de recevoir du travail { #when-one-copy-stops-getting-work }

Une copie de Honeygain peut rester connectée et ne recevoir presque aucun trafic pendant plusieurs jours, tandis que vos autres copies continuent de fonctionner. Son conteneur tourne, son journal semble normal et votre solde continue d’augmenter grâce aux autres copies, si bien que rien d’autre ne le signale.

Si vous exécutez au moins deux copies, CashPilotClub compare le trafic envoyé par chacune. Lorsqu’une copie envoie moins de 5 % de la médiane des autres copies pendant 12 heures consécutives, CashPilotClub vous alerte dans la cloche et vos notifications. La médiane doit également atteindre au moins 10 Mo par heure pendant chacune de ces heures, afin qu’une période calme pour toutes les copies ne déclenche aucune alerte. L’alerte disparaît lorsque la copie transporte à nouveau du trafic. CashPilotClub ne redémarre pas la copie de lui-même. Examinez ses journaux et redémarrez-la depuis le tableau de bord si le blocage persiste.

## Configuration Docker { #docker-configuration }

- **Image :** `honeygain/honeygain`
- **Plateformes :** linux/amd64, linux/arm64, linux/arm/v7

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `HONEYGAIN_EMAIL` | Email | Oui | Non | L’e-mail de votre compte Honeygain |
| `HONEYGAIN_PASSWORD` | Password | Oui | Oui | Le mot de passe de votre compte Honeygain |
| `HONEYGAIN_DEVICE_NAME` | Device name | Non | Non | Nom affiché dans votre tableau de bord Honeygain (par défaut : `cashpilot-{hostname}`) |
