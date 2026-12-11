---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Crea una cuenta de Kryptex](https://pool.kryptex.com/?ref=2444cca8). Usa tu usuario de minería de Profile.

<small>Enlace de referido: el mantenedor de CashPilot puede ganar una comisión con él, lo que ayuda a que CashPilot siga siendo gratuito y mantenido.</small>

Ejecuta lolMiner en tu GPU para minar Tari Cuckaroo29. Consulta tu saldo en el panel de Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Descarga el archivo y abre una terminal en la carpeta donde lo guardaste.

Sustituye `MINING_USERNAME` por el usuario de minería de tu perfil y `Worker1` por un nombre para tu equipo. Para el nombre, usa entre 1 y 32 caracteres de `A-Z`, `a-z` o `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Consulta las participaciones aceptadas en las estadísticas de Kryptex Pool de tu usuario de minería.

- Comisión del minero 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Comisión del pool Kryptex 2% (PROP). Pago mínimo en la moneda nativa 200 XTM.
- [Retiros de la cuenta de Kryptex](https://www.kryptex.com/en/fees). En Lightning, la comisión es del 2 % y el retiro mínimo es de 0.00001 BTC. Los demás métodos varían.
