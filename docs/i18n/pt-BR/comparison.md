---
source_hash: db2bae11fa9c
---
# Como o CashPilotClub se compara { #how-cashpilot-compares }

Esta página compara o CashPilotClub com os outros projetos abertos que rodam vários apps de renda passiva no Docker. Verificamos cada projeto em 2026-12-09: o commit e a versão mais recentes, as estrelas e os provedores mortos que ele ainda inicia. Também relemos todas as células do IGM e do CashFactory nesse dia. As colunas do money4band e dos add-ons do HA descrevem as versões indicadas abaixo, que lemos em 2026-11-04. Lemos a coluna do CashPilotClub em 2026-11-28, e a do InternetIncome em 2026-12-09. Cada célula sobre outro projeto aponta para o arquivo de onde ela vem, em um commit fixo, para que você possa conferir por conta própria. Se uma célula estiver errada ou desatualizada, [abra uma issue](https://github.com/GeiserX/CashPilot/issues).

## Projetos comparados { #projects-compared }

| Projeto | O que verificamos | Estrelas em 2026-12-09 | Licença |
|---|---|---|---|
| [money4band][m4b-tree] | Versão 5.0.0, commit da tag `af9d903` (2026-07-25) | 476 | GPL-3.0 |
| [income-generator][igm-tree] (IGM) | Versão 3.0.0-beta.10, commit da tag `79f0193` (2026-12-04), mais o que o README afirma sobre o binário fechado dele | 245 | Proprietária, [licença própria v1.4][igm-license] |
| [InternetIncome][ii-tree] | `main` em `91c3389` (2026-12-07) | 259 | Sem arquivo LICENSE. O [README][ii-license] permite copiar o original e proíbe distribuir cópias modificadas |
| [CashFactory][cf-tree] | `main` em `0ff4bd0` (2025-04-08) | 410 | O arquivo [LICENSE][cf-license-file] é GPL-3.0, mas o [README][cf-license] proíbe distribuir cópias modificadas |
| [home-assistant-passive-income][ha-tree] (add-ons do HA) | Versão 2.0.6, `bf4b9f4` (2026-11-03) | 106 | Unlicense |
| CashPilotClub | O catálogo atual em `main`: as contagens da coluna dele são geradas, então mudam a cada alteração do catálogo | 91 | GPL-3.0 |

O money4band tinha duas linhas de código quando verificamos. O branch padrão `main` (`3bfafb1`) continha o código 4.x, e a versão 5.0.0 era construída a partir de um histórico separado. Desde então, o `main` passou para a 5.x. Ele está em `de001e9` (2026-11-23), três commits depois da versão 5.1.2. Esta página compara a versão 5.0.0.

A UI web, o gerenciamento de frota e o binário instalador do IGM são de código fechado e não estão no repositório. Quando uma célula depende deles, ela diz "o README afirma" e aponta para a linha do README. Todo o resto da coluna do IGM vem dos scripts shell e dos arquivos compose do repositório.

Ficaram de fora: [earning-machine](https://github.com/jf-m/earning-machine) e [passiveMachine](https://github.com/Xpl0itU/passiveMachine) não têm commits desde 2024. Uma busca no GitHub não encontrou mais nada mantido que rode mais de um app, apenas imagens de um único app.

## Versão curta { #short-version }

- **InternetIncome, money4band, IGM e, desde a v1.69.0, o CashPilotClub conseguem ganhar em vários IPs por meio de proxies.** Os três primeiros rodam cada app uma vez por proxy, e os proxies são o recurso principal do InternetIncome. O CashPilotClub roda cópias extras de um serviço já implantado em um worker, cada uma por um proxy SOCKS5, HTTP CONNECT ou exit node do Tailscale ([cópias via proxy](proxies.md)).
- **O InternetIncome inicia 25 apps, o IGM inicia 20 e o worker do CashPilotClub inicia <!-- n:docker -->31<!-- /n -->.** O CashPilotClub acompanha mais serviços no total (<!-- n:live -->63<!-- /n -->) porque também segue serviços de extensão de navegador, desktop e GPU que ele não roda. Desde a v1.64.0, ele também consegue rodar qualquer imagem que você indicar como um [serviço personalizado](custom-services.md).
- **O money4band e o IGM resgatam recompensas diárias por você, e o CashPilotClub não.** O money4band e o IGM mantêm as imagens dos apps atualizadas com o Watchtower. No money4band, o Watchtower fica com o socket do Docker. No IGM, ele passa por um socket proxy depois que o IGM Guard faz a troca, e fica com o socket quando o Guard está desativado. Desde a v3.2.1, o CashPilotClub tem a própria verificação diária, por meio do socket proxy dele. Instalações novas se atualizam sozinhas, e instalações atualizadas começam com a verificação desativada. Ela ignora imagens fixadas por digest. Quando um novo build falha, ela inicia o contêiner antigo de novo e avisa você se isso também falhar.
- **O CashPilotClub é o único aqui que lê os saldos das suas contas nos provedores e mantém um histórico.** O money4band 5.0.0 mostra estimativas do próprio catálogo, e não das suas contas. Os outros apontam para o painel de cada provedor.
- **O CashPilotClub é o único de código aberto aqui com uma única UI para vários servidores.** O README do IGM afirma ter gerenciamento de frota, mas esse código está no binário fechado.
- **O CashPilotClub (desde a v1.70.0) e o IGM (desde a 3.0.0-beta.10, 2026-12-04) mantêm os contêineres dos apps de renda fora da sua LAN por padrão, com limites.** No IGM, o padrão vale para instalações novas e instalações que ainda não têm nenhum app do IGM. Uma instalação que já roda apps do IGM continua com ele desativado até você ativar o IGM Guard ([notas da versão][igm-release], [código][igm-guard-mode]). No CashPilotClub, ele vem ativado em instalações novas e em instalações atualizadas sem nenhum app de renda na bridge padrão do Docker. Uma instalação atualizada cujos apps de renda já estão nessa bridge os mantém lá até você ativar o isolamento, e uma rede que você indicar em `CASHPILOT_CONTAINER_NETWORK` não recebe nenhuma barreira do CashPilotClub ([isolamento](isolation.md#modes)). Desde a 2.0.7, o Mysterium também roda atrás da barreira; um nó implantado até a 2.0.6 fica na rede do host, sem barreira, até você reimplantá-lo ([Mysterium atrás da barreira](mysterium-fence.md)).
- **Todos os outros projetos aqui ainda iniciam o IPRoyal Pawns, que encerrou o compartilhamento de largura de banda em 2026 ([Pawns][pawns-end]).** O IGM ainda oferece 5 provedores mortos, o InternetIncome 4, o money4band 5.0.0 3 (1 na 5.1.2), o CashFactory 2 e os add-ons do HA 1 ([linha abaixo](#side-by-side)). O CashPilotClub mantém um catálogo cuidado: ele oculta todo provedor que marca como morto e se recusa a implantá-lo. [Serviços descontinuados](discontinued-services.md) dá o motivo da maioria deles. Uma verificação semanal procura links de provedores que pararam de funcionar ([workflow][cp-liveness]).

## Lado a lado { #side-by-side }

A coluna do CashPilotClub descreve o catálogo atual em `main`, e não uma versão: as contagens dela são geradas a partir do catálogo, então, entre uma versão e outra, elas podem descrever código ainda não lançado. Cada célula dela é curta, e as [notas abaixo da tabela](#cashpilot-notes) trazem os detalhes e os links para o código. As outras colunas descrevem os commits da tabela acima.

| | CashPilotClub | money4band 5.0.0 | IGM | InternetIncome | CashFactory | Add-ons do HA |
|---|---|---|---|---|---|---|
| Apps que ele consegue iniciar (veja [como contamos](#how-we-counted)) | <!-- n:docker -->31<!-- /n --> rodados pelo worker, mais [imagens personalizadas](custom-services.md); <!-- n:live -->63<!-- /n --> acompanhados no total | 15 ([catálogo][m4b-catalog]). O README diz 35, o que [inclui][m4b-readme-35] apps da comunidade e apps abandonados | 20 ([apps.json][igm-apps]) | 25 ([script][ii-script]) | 11 ([arquivo compose][cf-compose]) | 10 ([pastas de add-ons][ha-tree]) |
| Provedores mortos que ele ainda inicia (veja [como contamos](#how-we-counted)) | Nenhum. Um provedor marcado como morto, quebrado ou abandonado fica oculto e é recusado na implantação ([código][cp-undeployable]) | 3 de 15: IPRoyal Pawns, BearShare e PacketShare ([catálogo][m4b-catalog]). A versão 5.1.2 removeu o BearShare e o PacketShare e ainda inicia o Pawns ([5.1.2][m4b-512-pawns]) | 5 dos 20 em `apps.json`: Pawns, Peer2Profit, SpeedShare, GagaNode e WizardGain ([apps][igm-apps]). Os arquivos compose dele também ainda definem o BearShare e o PacketShare, 7 ao todo ([compose][igm-bearshare], [compose][igm-packetshare]) | 4 de 25: Pawns, PacketShare, Peer2Profit e WizardGain ([script][ii-pawns], [2][ii-packetshare], [3][ii-p2p], [4][ii-wizardgain]). O bloco DePIN dele também faz login no Gradient, cujas recompensas de nó terminaram em agosto de 2025 ([script][ii-depin]) | 2 de 11: Pawns e Peer2Profit ([compose][cf-dead]) | 1 de 10: Pawns ([add-on][ha-pawns]) |
| Como instalar | Docker Compose: uma UI, mais um worker em cada servidor ([frota](fleet.md)) | CLI em Python ou um binário pré-compilado que gera um arquivo compose ([versão][m4b-tree]) | Instalador `curl \| sh` ([README][igm-install]) que baixa um binário fechado, verificado apenas contra um arquivo SHA256SUMS da mesma versão ([instalador][igm-installer-sums]) | Um único script bash de 1.788 linhas que chama `sudo docker run` ([script][ii-script]) | Um arquivo compose estático mais um `setup.sh` executado com sudo ([setup][cf-setup]) | Um repositório de add-ons do Home Assistant; exige Home Assistant OS ou Supervised |
| Vários servidores, uma visão | Sim ([frota](fleet.md)) | Não, uma stack por dispositivo | O README afirma que sim, no binário fechado ([README][igm-features]) | Não | Não | Não |
| Vários proxies ou IPs | Sim, por proxies SOCKS5, HTTP CONNECT ou exit nodes do Tailscale ([cópias via proxy](proxies.md), [notas](#cashpilot-notes)) | Sim ([README][m4b-features], [código][m4b-multiproxy]) | Sim ([README][igm-features], [compose][igm-proxy]) | Sim, é o recurso principal ([README][ii-readme-top]) | Não | Não |
| Ganhos | <!-- n:collectors -->21<!-- /n --> coletores leem os saldos das suas contas nos provedores e mantêm um histórico | Estimativas a partir das faixas do catálogo, e não dados da conta ([código][m4b-earnings]) | Nada encontrado nos scripts | Nenhum | Nenhum | Nenhum |
| Pagamentos | Propõe um pagamento quando um saldo cai e o registra depois que você confirma ([schema][cp-payouts]) | Nenhum | Nenhum | Nenhum | Nenhum | Nenhum |
| Resgate de recompensas diárias | Não | Sim, sidecars ([README][m4b-features]) | Sim ([README][igm-features], [compose][igm-sidecars]) | Não | Não | Não |
| Credenciais em repouso | Criptografadas (Fernet) no banco de dados da UI. Desde a v3.1.0, a chave pode ficar fora da pasta de dados, como um Docker secret ou vinda de um gerenciador de segredos ([notas](#cashpilot-notes)) | Criptografadas (Fernet); o arquivo de chave fica no diretório de dados ([código][m4b-crypto]) | Criptografadas (AES-256 com openssl); o arquivo de chave fica ao lado do cofre ([código][igm-encryptor]) | Texto puro em `properties.conf`; algumas senhas são passadas como argumentos do `docker run` ([script][ii-password-arg]) | Texto puro em `.env` ([arquivo][cf-env]) | Opções do add-on, armazenadas pelo Supervisor em `/data/options.json` ([documentação do HA][ha-options]) |
| Configurações dos contêineres dos apps de renda | Capabilities removidas, exceto as que o catálogo concede; `no-new-privileges`, um limite de pids; privilegiados recusados ([notas](#cashpilot-notes)) | `no-new-privileges` em todo serviço não privilegiado ([código][m4b-nnp]); o contêiner de proxy é privilegiado com `NET_ADMIN` ([template][m4b-tun]) | Nada definido nos serviços dos apps; o Mysterium recebe `NET_ADMIN` ([compose][igm-hosting-myst]); o contêiner de proxy recebe `NET_ADMIN`, com `no-new-privileges` e um limite de pids ([compose][igm-proxy]) | O Ebesucher roda com `seccomp=unconfined` ([script][ii-seccomp]); os contêineres de proxy e o Mysterium recebem `NET_ADMIN` | Nada definido | Nenhum add-on pede modo privilegiado, rede do host ou acesso à API do Docker ([exemplo de configuração][ha-config]) |
| Socket do Docker montado em | O socket proxy, que filtra cada chamada, e um contêiner de execução única quando você migra uma instalação mais antiga ([notas](#cashpilot-notes)) | Watchtower ([template][m4b-watchtower]) | Com o IGM Guard ativado, o padrão em instalações novas: um socket proxy (sockguard) em uma rede interna, que o Watchtower chama ([compose][igm-sockguard]). Se essa troca falhar, o IGM avisa e o Watchtower mantém o socket bruto ([código][igm-guard-switch]). Com o Guard desativado: Watchtower, com o socket bruto ([compose][igm-watchtower-raw]). O sistema de arquivos raiz do Watchtower é somente leitura e ele define `no-new-privileges` ([compose][igm-watchtower]) | Quatro contêineres auxiliares de reinicialização ([script][ii-sock-helper]) e o Watchtower ([script][ii-watchtower]) | Portainer, publicado nas portas 8000, 9000 e 9443 em todas as interfaces ([compose][cf-portainer]), e dois Watchtowers ([compose][cf-watchtower-ps], [compose][cf-watchtower-efm]) | Nenhum |
| Tags de imagem | Toda imagem de app de renda do catálogo que o worker consegue implantar (<!-- n:digest_pinned -->31<!-- /n --> de <!-- n:docker -->31<!-- /n -->) é fixada por digest, o que um teste verifica ([teste][cp-pin-test]). Um [serviço personalizado](custom-services.md) pode usar uma tag sem digest | As 15 imagens de apps usam `:latest` ([exemplo][m4b-image]); contêiner de proxy fixado na v2.6.0, Watchtower em `:1` | Quase sempre sem tag, então o Docker usa `latest` ([compose][igm-hosting]). Alguns apps recebem uma tag do `apps.json`, como o `:alpine` do EarnApp em todas as plataformas e as tags ARM do Traffmonetizer ([apps][igm-apps]) | Quase sempre `:latest` ([exemplo][ii-seccomp]); EarnApp `:lite`, Honeygain fixado na 0.6.6 quando via proxy em amd64 ([script][ii-honeygain]), tags por arquitetura do Traffmonetizer em ARM; Watchtower `:nightly` | `:latest` ou sem tag, exceto EarnApp `:lite` ([compose][cf-compose]) | Uma versão por add-on, atualizada por um job diário de CI ([workflow][ha-bump], [exemplo][ha-dockerfile]) |
| Atualização das imagens dos apps | Desde a v3.2.1, uma verificação diária que você define por frota, máquina ou app: desativada, só notificar ou atualizar automaticamente. Instalações novas começam em atualizar automaticamente, e instalações atualizadas em desativada. Imagens fixadas por digest são ignoradas. Um contêiner novo que falha em até 2 minutos é substituído pelo antigo, e você é avisado se o antigo não iniciar ([atualizações de imagens](image-updates.md), [código][cp-image-updates]) | Watchtower ([template][m4b-watchtower]) | Watchtower a cada 4 horas ([compose][igm-watchtower]) | Watchtower uma vez por dia, se você ativar ([script][ii-watchtower]) | Dois Watchtowers, cada um limitado a um app, PacketStream ([compose][cf-watchtower-ps]) e EarnFM ([compose][cf-watchtower-efm]); os outros 9 apps não são atualizados | Atualizações de add-ons do Home Assistant |
| Isolamento da LAN | Ativado por padrão em instalações novas no Docker, mas não no Podman ([isolamento](isolation.md#lan-isolation-by-default), [notas](#cashpilot-notes)) | Sub-rede de bridge própria ([config][m4b-subnet]), que não bloqueia a LAN | IGM Guard, ativado por padrão em instalações novas desde a 3.0.0-beta.10. Uma tabela de firewall descarta as faixas privadas, a faixa da tailnet, os metadados link-local e o tráfego para o host ([código][igm-guard]). Uma instalação que já roda apps do IGM continua com ele desativado até você ativá-lo ([código][igm-guard-mode], [notas da versão][igm-release]) | Nada encontrado | Nada encontrado | Nada encontrado |
| ARM | UI e worker arm64, com uma verificação de plataforma antes de cada implantação ([ARM](arm.md)) | Binários arm64 e armv7 ([versão][m4b-release]) | O README afirma amd64 e arm64, arm32 com limitações, e configura o QEMU ([README][igm-arch]) | Precisa de emulação binfmt para imagens só amd64 ([README][ii-arm]) | O README diz que não funciona em um Raspberry Pi ([README][cf-raspberry]) | Por add-on; o ProxyRack é só amd64 ([config][ha-proxyrack]) |
| UI | UI web, mais clientes Desktop, Android, MCP e Home Assistant | CLI, menus e um painel web local vinculado a 127.0.0.1 por padrão ([código][m4b-bind]) | CLI, menus e, segundo o README, uma UI web na porta 4747 acessível pela LAN ([README][igm-webui]) | Nenhuma, é um script | Uma página de favoritos na porta 80 mais o Portainer ([README][cf-ui]) | O painel de add-ons do Home Assistant |
| Versão mais recente | v3.6.0, 2026-12-08 | 5.1.2, 2026-11-20. Esta página compara a 5.0.0 | 3.0.0-beta.10, 2026-12-04 | Sem versões numeradas | v1.10, 2024-07-17 | 2.0.10, 2026-11-17. Esta página compara a 2.0.6 |
| Chamadas de saída além dos apps | Verificação de atualizações, consulta do IP público, taxas de câmbio e saldos on-chain ([notas](#cashpilot-notes)) | GitHub releases, para a verificação de atualização ([código][m4b-updater]); Docker Hub e ghcr.io, para verificar as tags de imagem ([código][m4b-registry]); quando você roda a verificação de IP, `api.ipify.org`, `ifconfig.me` ou `icanhazip.com` para o seu IP público e `ip-api.com` por HTTP simples para as pontuações de IP ([código][m4b-ipscore]) | GitHub releases ([código][igm-version]); `api.ipify.org`, `ifconfig.me` ou `icanhazip.com` para o seu IP público ([código][igm-ifconfig]); `ip-api.com` por HTTP simples para as pontuações de IP ([código][igm-ipscore]). O binário fechado não foi verificado | Nada encontrado | Nada encontrado | Nada encontrado |

### Notas sobre a coluna do CashPilotClub { #cashpilot-notes }

- **Vários proxies ou IPs.** Desde a v1.69.0, o CashPilotClub roda cópias extras de um serviço já implantado em um worker, cada uma pelo seu próprio proxy. SOCKS5 e HTTP CONNECT só transportam TCP: o túnel só deixa sair TCP para a porta do proxy, então os relays UDP do SOCKS5 são descartados. Um exit node do Tailscale também transporta UDP. O app de renda compartilha o namespace de rede de um contêiner de túnel ([código][cp-proxy-deploy]). Esse namespace só deixa sair o loopback, o túnel e a própria conexão do túnel com o proxy: TCP para o endereço e a porta dele, ou os pacotes marcados do tailscaled ([firewall do túnel][cp-tunnel-fw]). Desde a v3.2.1, uma cópia que tem `NET_ADMIN`, `NET_RAW` ou `/dev/net/tun` recebe um namespace próprio em uma rede interna, cuja única saída é um gate. O gate aplica essas regras no próprio namespace, fora do alcance da cópia ([túneis isolados](proxies.md#copies-that-need-net_admin-or-net_raw)). Assim, um proxy morto faz o app de renda parar em vez de vazar o tráfego dele ([como funciona](proxies.md#how-it-works)). Um serviço não pode rodar por um proxy quando precisa de rede do host, portas publicadas, uma GPU, um dispositivo do host que não seja `/dev/net/tun` ou `SYS_ADMIN`, ou quando os termos dele proíbem proxies ou contêineres. Uma cópia também não pode compartilhar uma pasta do host com o original. Desde a v3.2.1, `NET_ADMIN`, `NET_RAW` e `/dev/net/tun` rodam depois que o proprietário marca cada um; antes, cada um era recusado. Um serviço cujos termos podem suspender a conta (Honeygain) rodava antes e agora também precisa de uma marcação. Por isso, desde a v3.2.1, <!-- n:noproxy -->15<!-- /n --> dos <!-- n:docker -->31<!-- /n --> apps de renda só ganham a partir do IP do próprio servidor ([o que não pode](proxies.md#what-cannot-run-through-a-proxy)).
- **Ganhos.** Alguns coletores precisam de um cookie ou token copiado do seu navegador, e alguns desses expiram. O guia de cada serviço diz quais.
- **Credenciais em repouso.** Por padrão, a UI guarda o arquivo da chave de criptografia no mesmo volume de dados que o banco de dados ([código][cp-fernet]). Desde a v3.1.0, `CASHPILOT_ENCRYPTION_KEY_FILE` leva a chave para fora dele, por exemplo para um Docker secret ou um gerenciador de segredos. A UI então se recusa a iniciar com uma chave que não descriptografa nenhuma das credenciais armazenadas ([guia](encryption-key.md)). As credenciais dos apps de renda chegam a cada worker como variáveis de ambiente do contêiner, então, por padrão, ficam em texto puro na configuração do Docker desse worker (`docker inspect`). Desde a v3.1.0, com `CASHPILOT_EARNER_SECRETS=file`, o worker mantém as senhas da maioria dos apps de renda do catálogo fora dessa configuração ([guia](earner-secrets.md)).
- **Configurações dos contêineres dos apps de renda.** O worker remove todas as capabilities e depois adiciona de volta as que o catálogo lista para o serviço. Ele define `no-new-privileges` e um limite de pids, e recusa contêineres privilegiados ([código][cp-hardening], [código][cp-privileged], [padrões de segurança](security-defaults.md)). O Mysterium roda no próprio namespace de rede, na bridge atrás da barreira, com `NET_ADMIN`, `SETUID` e `SETGID`, em uma imagem fixada por digest ([catálogo][cp-myst]). Um runtime gVisor opcional pode adicionar um kernel em espaço de usuário ([runtimes](security-defaults.md#container-runtimes-gvisor-where-it-works)).
- **Socket do Docker.** Desde a v1.71.0, o worker não tem socket. O socket proxy fica com ele: `drumsergio/cashpilot-socket-proxy`, com a política do sockguard embutida na imagem ([compose][cp-sock]). A filtragem dele é o controle. A montagem `:ro` dele não é, porque um bind somente leitura de um socket Unix ainda permite a API completa do Docker. O worker recebe uma cópia filtrada que recusa contêineres privilegiados, binds de `/` ou do socket, e capabilities ou dispositivos fora dos do catálogo ([socket proxy](security-defaults.md#docker-socket-proxy)). Um app de renda nunca recebe o socket ([código][cp-mounts]). Desde o sockguard 2.4.10, o proxy só faz o bind de um caminho do host listado como o próprio caminho, então um symlink colocado em uma pasta permitida não leva a lugar nenhum, e, desde a v4.0.2, o `cashpilot-socket-proxy` recusa, ao iniciar, caminhos aninhados em `CASHPILOT_PROXY_BIND_MOUNTS` e `CASHPILOT_COMPOSE_DIR` ([detalhes](security-defaults.md#docker-socket-proxy)). As listagens do TrueNAS e do Cosmos, e um worker do Unraid instalado antes do template do proxy, ainda montam o socket bruto no worker ([lojas de apps](app-stores.md)).
- **Isolamento da LAN.** Ativado por padrão desde a v1.70.0, em instalações novas e em instalações atualizadas sem nenhum app de renda na bridge padrão do Docker. O worker coloca os apps de renda na própria bridge e grava uma tabela de firewall para ela ([código][cp-fence]). A tabela descarta as faixas privadas, a faixa da tailnet, os metadados da nuvem, as sub-redes conectadas ao host e o próprio host. Com a detecção de IP público ativada, ela também descarta o IP público da casa ([isolamento](isolation.md#lan-isolation-by-default)). Uma instalação atualizada cujos apps de renda já estão na bridge padrão fica lá até você clicar em **Turn on isolation** (Ativar o isolamento). `CASHPILOT_ISOLATION=off` o desativa. Com `CASHPILOT_CONTAINER_NETWORK` definido, o CashPilotClub não grava nenhuma barreira para essa rede, e as regras de firewall ficam por sua conta. No Podman não há barreira, e a página da frota avisa isso ([modos](isolation.md#modes), [código][cp-fence-mode]). Desde a 2.0.7, o Mysterium também fica atrás da barreira. Um nó implantado até a 2.0.6 fica na rede do host até você reimplantá-lo ([Mysterium atrás da barreira](mysterium-fence.md)). Uma verificação mostra o que os apps de renda conseguem alcançar ([verificação](isolation-check.md)).
- **Chamadas de saída.** Além dos próprios apps, o CashPilotClub chama:
    - GitHub releases, uma vez por dia, para a verificação de atualizações (`CASHPILOT_UPDATE_CHECK=off` desativa, [código][cp-update]).
    - `api.ipify.org`, `ifconfig.me` ou `icanhazip.com` uma vez por hora a partir de cada worker, para o IP público dele (`CASHPILOT_EGRESS_DETECT=off` desativa, [código][cp-egress]).
    - CoinGecko e Frankfurter, para as taxas de câmbio ([código][cp-rates]).
    - mempool.space, api.kaspa.org e nós RPC públicos de Ethereum, Ethereum Classic, Polygon e Solana, para os [saldos on-chain](onchain.md).
    - iptoasn.com, para a tabela de nomes de rede do CashPilotClub, no máximo uma vez por semana, enquanto um worker estiver com a [atividade](activity.md#network-names-and-countries) ativada ou as verificações de IP não estiverem desativadas ([código][cp-ipgeo]).
    - GitHub (raw.githubusercontent.com), check.torproject.org e spamhaus.org, para as listas de [qualidade do IP](ip-quality.md), no máximo uma vez por dia (a lista do Tor a cada 6 horas). Nenhum endereço de saída é enviado. Settings → IP checks → Off (Configurações → Verificações de IP → Desativado) interrompe essas chamadas.
    - proxycheck.io, api.ipapi.is e api.abuseipdb.com, só quando o proprietário muda as verificações de IP para online. Cada um recebe o endereço de saída que verifica ([qualidade do IP](ip-quality.md#the-online-services)).
    - cada provedor, para os coletores.

    O próprio painel serve as fontes e o Chart.js, então uma visualização de página não chama nenhuma CDN.

Nenhum dos projetos envia telemetria de uso no código que lemos. O binário fechado do IGM não pôde ser lido.

Todos os projetos aqui passam as credenciais dos apps aos contêineres como variáveis de ambiente, e o InternetIncome também passa algumas como argumentos de comando, então, no host que roda os apps, elas ficam em texto puro na configuração dos contêineres do Docker (`Env` e `Args` no `docker inspect`), legíveis por qualquer pessoa com acesso ao Docker. Desde a v3.1.0, o CashPilotClub pode, opcionalmente, manter as senhas da maioria dos apps de renda do catálogo fora dela (veja as notas do CashPilotClub). A linha "Credenciais em repouso" descreve apenas a cópia armazenada.

## Como contamos { #how-we-counted }

- **CashPilotClub.** Serviços do catálogo com status active ou beta e uma imagem Docker, sem contar computação com GPU nem pools de mineração. O número desta página vem de `cashpilot-tools-catalog generate-readme-tables`, e o CI falha se ele divergir.
- **money4band 5.0.0.** Um arquivo JSON por app em `config/catalog/supported/`: 15. Os "35 apps" do README também contam o catálogo da comunidade, que vem desativado por padrão ([config][m4b-community]), apps sem imagem Docker e apps abandonados.
- **IGM.** Entradas em `apps.json`: 20, todas ativadas. O contêiner de proxy, o Watchtower e os sidecars de resgate não entram na conta.
- **InternetIncome.** Cada bloco de comentário `# Starting ... container` em `internetIncome.sh`, exceto os blocos do proxy e do Watchtower: 26. Os blocos de Chrome e Firefox do Ebesucher são um único app, assim como EarnFM e EarnFM Fleetshare, que usam a mesma conta EarnFM. O bloco das extensões DePIN inicia Grass e Gradient ([script][ii-depin]), dois apps. Total: 25. A tabela do README lista 30 apps, alguns só com um link de cadastro.
- **CashFactory.** Serviços de renda em `docker-compose.yml`: 11. O Portainer, o servidor web e os dois Watchtowers não entram na conta. Um serviço está comentado.
- **Add-ons do HA.** Pastas de add-on com um arquivo de configuração: 10. Nove usam `config.yaml` e o EarnFM usa `config.yml` ([EarnFM][ha-earnfm]).
- **Provedores mortos.** Um provedor conta como morto quando a nossa página de [serviços descontinuados](discontinued-services.md) o lista como morto. O Pawns também conta: a própria página dele diz que ele não oferece mais compartilhamento de largura de banda ([Pawns][pawns-end]). Verificamos cada lista em 2026-12-09.

Não verificamos se cada app de cada lista ainda paga.

[m4b-tree]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28
[m4b-release]: https://github.com/MRColorR/money4band/releases/tag/5.0.0
[m4b-catalog]: https://github.com/MRColorR/money4band/tree/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported
[m4b-readme-35]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L114-L116
[m4b-features]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/README.md?plain=1#L98-L102
[m4b-multiproxy]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/multiproxy.py
[m4b-earnings]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/apps/earnings.py#L36-L48
[m4b-crypto]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/core/crypto.py#L20-L22
[m4b-nnp]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/compose_builder.py#L459-L462
[m4b-tun]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L54-L67
[m4b-watchtower]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/template/user-config.json#L78-L97
[m4b-image]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/catalog/supported/HONEYGAIN.json
[m4b-subnet]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L362
[m4b-community]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/config/m4b-config.json#L375-L381
[m4b-bind]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/api/server.py#L613-L624
[m4b-updater]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/updater.py#L165-L168
[m4b-registry]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/docker/checker.py#L15-L16
[m4b-ipscore]: https://github.com/MRColorR/money4band/blob/af9d903e1908f5e7fc205ab6871bad2e0ca51f28/money4band/network/ip_scorer.py#L24-L30
[m4b-512-pawns]: https://github.com/MRColorR/money4band/blob/eebbdd410131e4b0fd4c9f9d49f84dc60e6a0e3d/config/catalog/supported/IPROYALPAWNS.json

[igm-tree]: https://github.com/XternA/income-generator/tree/79f019398b3c5aceecd9a4c00431a21986f7a7e5
[igm-license]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/LICENSE
[igm-apps]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/apps.json
[igm-features]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L28-L37
[igm-install]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L49
[igm-webui]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L79
[igm-arch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/README.md?plain=1#L126-L132
[igm-installer-sums]: https://github.com/XternA/income-generator/blob/662225aa9ca009a991d1c6247a369ef20adc6850/install.sh#L291-L302
[igm-proxy]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.proxy.yml#L1-L48
[igm-sidecars]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.service.yml
[igm-hosting]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml
[igm-hosting-myst]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L105-L116
[igm-watchtower]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L1-L40
[igm-encryptor]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/encryptor.sh#L15-L22
[igm-version]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/version.sh#L8
[igm-ifconfig]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/core/network.sh#L8-L15
[igm-release]: https://github.com/XternA/income-generator/releases/tag/3.0.0-beta.10
[igm-sockguard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.yml#L41-L73
[igm-watchtower-raw]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.watchtower-raw.yml
[igm-guard]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L149-L185
[igm-guard-mode]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L289-L307
[igm-guard-switch]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/runtime/guard/guard.sh#L404-L410
[igm-bearshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.hosting.yml#L186-L198
[igm-packetshare]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/compose/compose.single.yml#L57-L70
[igm-ipscore]: https://github.com/XternA/income-generator/blob/79f019398b3c5aceecd9a4c00431a21986f7a7e5/scripts/ip/ip-score.sh#L94-L97

[ii-tree]: https://github.com/engageub/InternetIncome/tree/91c33890e8c93899e16f9e6bf82e75d9ff42a89b
[ii-license]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L142-L145
[ii-readme-top]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L1-L6
[ii-arm]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/README.md?plain=1#L81-L85
[ii-script]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh
[ii-sock-helper]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L538
[ii-seccomp]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L562
[ii-password-arg]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1056
[ii-depin]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1068-L1080
[ii-pawns]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1007-L1025
[ii-packetshare]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1049-L1067
[ii-p2p]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1120-L1138
[ii-wizardgain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1194-L1212
[ii-honeygain]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1095-L1100
[ii-watchtower]: https://github.com/engageub/InternetIncome/blob/91c33890e8c93899e16f9e6bf82e75d9ff42a89b/internetIncome.sh#L1439-L1445

[cf-tree]: https://github.com/OlivierGaland/CashFactory/tree/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94
[cf-license-file]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/LICENSE
[cf-license]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L50-L53
[cf-raspberry]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L61
[cf-ui]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/README.md?plain=1#L46-L47
[cf-compose]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml
[cf-portainer]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L28-L36
[cf-watchtower-ps]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L131-L145
[cf-watchtower-efm]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L254-L268
[cf-env]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/.env#L25-L26
[cf-dead]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/docker-compose.yml#L83-L115
[cf-setup]: https://github.com/OlivierGaland/CashFactory/blob/0ff4bd0c3b020d82c91e095db43ba5c9e356ac94/setup.sh#L12

[ha-tree]: https://github.com/bvlinsky/home-assistant-passive-income/tree/bf4b9f4558a06fef28154cde51d2aff087713b0e
[ha-config]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/config.yaml
[ha-proxyrack]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/proxyrack/config.yaml
[ha-dockerfile]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/honeygain/Dockerfile#L1
[ha-bump]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/.github/workflows/update-addon-versions.yml#L5
[ha-pawns]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/pawns/config.yaml
[ha-earnfm]: https://github.com/bvlinsky/home-assistant-passive-income/blob/bf4b9f4558a06fef28154cde51d2aff087713b0e/earnfm/config.yml
[ha-options]: https://developers.home-assistant.io/docs/add-ons/configuration#options--schema

[cp-payouts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L541-L557
[cp-fernet]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/database.py#L51
[cp-hardening]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/orchestrator.py#L1534-L1541
[cp-privileged]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1977-L1978
[cp-mounts]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L1586-L1631
[cp-myst]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/services/bandwidth/mysterium.yml#L25-L27
[cp-pin-test]: https://github.com/GeiserX/CashPilot/blob/02664c39a36d04c1555bfda169f478323d6d48e3/tests/test_catalog_image_pins.py#L16-L46
[cp-sock]: https://github.com/GeiserX/CashPilot/blob/4e205e8f02b812ee9dc2d72e4b3f5622f2d4322b/docker-compose.yml#L146-L205
[cp-update]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/update_check.py#L46-L56
[cp-rates]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/exchange_rates.py#L125-L145
[cp-egress]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/worker_api.py#L373-L380
[cp-proxy-deploy]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/proxy_tunnel.py#L1145
[cp-tunnel-fw]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/tunnel/cp-tunnel#L1-L27
[cp-fence]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L103-L125
[cp-fence-mode]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/lan_fence.py#L29-L52
[cp-ipgeo]: https://github.com/GeiserX/CashPilot/blob/47a07fbd3dc1a723fd41c6f22ec6bc9b619699db/app/ipgeo.py#L1-L40
[cp-image-updates]: https://github.com/GeiserX/CashPilot/blob/cd7d87e25109b2ac838cc56a742760e0c456aed5/app/image_updates.py#L19-L30
[cp-undeployable]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/app/constants.py#L50-L54
[cp-liveness]: https://github.com/GeiserX/CashPilot/blob/b9ea4df631f0aa270acd1640784cc184e7370254/.github/workflows/catalog-liveness.yml#L1-L10

[pawns-end]: https://pawns.app/llm-info/
