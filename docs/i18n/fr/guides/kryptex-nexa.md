---
source_hash: 81a67329abcc
---
# Kryptex Pool (Nexa) { #kryptex-pool-nexa }

[Créez un compte Kryptex](https://pool.kryptex.com/?ref=2444cca8). Utilisez le nom de minage indiqué dans Profile.

<small>Lien de parrainage : le mainteneur de CashPilot peut toucher une commission grâce à lui, ce qui aide à garder CashPilot gratuit et maintenu.</small>

Lancez lolMiner sur votre GPU pour miner Nexa. Consultez votre solde dans le tableau de bord Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Téléchargez l’archive, puis ouvrez un terminal dans le dossier où vous l’avez enregistrée.

Remplacez `MINING_USERNAME` par le nom de minage de votre profil et `Worker1` par un nom pour votre machine. Utilisez de 1 à 32 caractères parmi `A-Z`, `a-z` ou `0-9` pour le nom de la machine.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo NEXA --pool nexa.kryptex.network:8026 \
    --tls on --user MINING_USERNAME/Worker1
```

Consultez les parts acceptées dans les statistiques de Kryptex Pool pour votre nom d’utilisateur de minage.

- Frais du mineur 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/blob/1.98a/README.md).
- Frais du pool Kryptex 3% (PPS+). Paiement minimum dans la devise d’origine 20000 NEXA.
- [Retraits du compte Kryptex](https://www.kryptex.com/en/fees). Sur Lightning, les frais sont de 2 % et le retrait minimum est de 0.00001 BTC. Les autres méthodes varient.
