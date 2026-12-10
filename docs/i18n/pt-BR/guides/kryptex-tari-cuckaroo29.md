---
source_hash: 1a166efa0926
---
# Kryptex Pool (Tari Cuckaroo29) { #kryptex-pool-tari-cuckaroo29 }

[Crie uma conta Kryptex](https://pool.kryptex.com/?ref=2444cca8). Use o usuário de mineração em Profile.

<small>Link de indicação: o mantenedor do CashPilot pode ganhar uma comissão com ele, o que ajuda a manter o CashPilot gratuito e com manutenção.</small>

Execute lolMiner na sua GPU para minerar Tari Cuckaroo29. Confira seu saldo no painel da Kryptex.

[lolMiner 1.98a](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a) · SHA-256 `lolMiner_v1.98a_Lin64.tar.gz`

Baixe o arquivo e abra um terminal na pasta onde você o salvou.

Substitua `MINING_USERNAME` pelo usuário de mineração do seu perfil e `Worker1` por um nome para sua máquina. No nome da máquina, use de 1 a 32 caracteres de `A-Z`, `a-z` ou `0-9`.

```sh
printf '%s  %s\n' '0b8078299654a12846e4967f1db3506409cfb8b1031687a910965d1a99c6f270' 'lolMiner_v1.98a_Lin64.tar.gz' | sha256sum -c - &&
  tar -xzf lolMiner_v1.98a_Lin64.tar.gz &&
  cd 1.98a &&
  ./lolMiner --algo CR29 --pool xtm-c29.kryptex.network:8040 \
    --tls on --user MINING_USERNAME/Worker1
```

Confira as participações aceitas nas estatísticas do Kryptex Pool para seu nome de usuário de mineração.

- Taxa do minerador 2%. [lolMiner](https://github.com/Lolliedieb/lolMiner-releases/releases/tag/1.98a).
- Taxa do pool Kryptex 2% (PROP). Pagamento mínimo na moeda nativa 200 XTM.
- [Saques da conta Kryptex](https://www.kryptex.com/en/fees). Na rede Lightning, a taxa de saque é de 2% e o mínimo é de 0.00001 BTC. As condições variam nos outros métodos.
