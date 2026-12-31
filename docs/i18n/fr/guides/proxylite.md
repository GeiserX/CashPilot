---
source_hash: 83dc46050e22
---
# ProxyLite { #proxylite }

> **Catégorie :** Partage de bande passante | **État :** Actif
>
> **Site web :** [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ)
>
> <small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

## Description { #description }

ProxyLite monétise votre trafic internet en partageant votre bande passante avec des organisations vérifiées. Il fonctionne aussi bien sur les connexions résidentielles que sur les connexions VPS ou de centre de données. Sa configuration simple ne nécessite qu’un identifiant utilisateur obtenu sur le tableau de bord.

## Estimation des gains { #earning-estimates }

| Mesure | Valeur |
|--------|-------|
| Retrait minimum | 1 000 pièces (10 RUB) ; cartes biélorusses 30 000 pièces (300 RUB) |
| Fréquence des paiements | Sur demande |
| Moyens de paiement | Sberbank, recharge mobile (Russie et certains pays de la CEI), YooMoney, Visa/Mastercard/Belcard (BY) |

> Vérifiez les retraits avant le déploiement. Notre compte (vérifié le 2026-12-31, 100 pièces = 1 RUB) n'affichait que quatre options : Sberbank (min. 1 000 pièces / 10 RUB, 0 % de frais, citoyens de la Fédération de Russie uniquement), recharge mobile pour la Russie, la Biélorussie, le Kazakhstan et certains pays de la CEI (min. 1 000 pièces / 10 RUB ; 3 000 pièces / 30 RUB dans certains pays de la CEI, 0 % de frais), YooMoney (min. 1 000 pièces / 10 RUB, 0 % de frais, disponible pour les citoyens de tous les pays) et cartes biélorusses Visa/MasterCard/Belcard (min. 30 000 pièces / 300 RUB, 0 % de frais ou 1,5 BYN pour les banques autres que BNB et BSB, converti en BYN). La page d'accueil publique de ProxyLite annonce toujours PayPal, les cryptomonnaies (Bitcoin) et Payeer et sa FAQ mentionne QIWI, mais aucune de ces options n'apparaissait dans notre compte.

> Les IP résidentielles rapportent davantage. Les connexions VPS ou de centre de données sont acceptées à des taux inférieurs.

## Prérequis { #requirements }

| Prérequis | Valeur |
|-------------|-------|
| IP résidentielle | Non |
| Bande passante minimale | Aucune |
| GPU requis | Non |
| Stockage minimal | Aucun |
| Plateformes prises en charge | Docker, Windows, Linux |

## Instructions de configuration { #setup-instructions }

### 1. Créer un compte { #1-create-an-account }

Inscrivez-vous sur [ProxyLite](https://proxylite.ru/?r=KMUPRZIZ). Ouvrez le lien, puis connectez-vous avec Google ou VK sur le site dans la même fenêtre de navigateur avant d’installer l’application, afin que le parrainage soit conservé.

<small>Lien de parrainage : le mainteneur de CashPilotClub peut toucher une commission grâce à lui.</small>

### 2. Obtenir vos identifiants { #2-get-your-credentials }

Après votre inscription à l’étape 1, votre User ID est visible dans votre tableau de bord ProxyLite. Il s’agit d’un identifiant numérique (par exemple `521465`).

### 3. Déployer avec CashPilotClub { #3-deploy-with-cashpilotclub }

Dans l’interface web de CashPilotClub, ouvrez **Catalog** (Catalogue) et cliquez sur **Add** (Ajouter) sur la ligne **ProxyLite**, ou cliquez sur **+ Add service** (+ Ajouter un service) dans la barre supérieure et sélectionnez-le à cet endroit. Collez votre User ID, puis cliquez sur **Deploy ProxyLite** (Déployer ProxyLite).

## Configuration Docker { #docker-configuration }

- **Image :** `proxylite/proxyservice`
- **Plateformes :** linux/amd64

### Variables d’environnement { #environment-variables }

| Variable | Libellé | Requis | Secret | Description |
|----------|-------|:--------:|:------:|-------------|
| `USER_ID` | User ID | Oui | Non | L’identifiant de votre compte ProxyLite (affiché dans votre tableau de bord ProxyLite après l’inscription) |
