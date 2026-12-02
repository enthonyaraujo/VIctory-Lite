# Etapa 08 — Integração e perfis de desempenho

## Baseline e diagnóstico interativo

A base é a `main` em `e1c3c86e821938d9ae1f9fa4b3be7cbe9c70a85a`, com as alterações locais da Etapa 07. Foram preservados o CLI e o executável de testes release em `target/stage08-results/etapa07.exe` e `etapa07-tests.exe`, com SHA-256 `9764EBB29B2B26151958D4F7B7877580DF717BD073B897458D421674F9CD7138` e `CF616D22A2F84DCEF40153AD22CC3DED43A2E37620F2177B6E6E55DF0F7CCE3A`. O teste interativo registrou a mesma revisão-base e identificou o executável com BLAKE3 `9c0ce98429a60bb06c4900ca9030d86b5e3d6e65d7b05ff145ee37a7c41b353f`.

O arquivo `victory-nvidia-play-20261202-092728-6284.log` tem 19.033 linhas e SHA-256 `A89D5CB354D99478266A7BDC47BA1E309714302AD4384A1E896B9396842212C2`. A leitura integral abrangeu 164 janelas de apresentação, 5.280 frames, 194 mensagens WARN e uma ERROR. A seleção histórica de pelo menos 1.000 draws/frame produziu 15 janelas de 3D. A média aritmética de seus FPS foi 6,57, com intervalo de 0,8 a 9,1. O maior tempo individual registrado foi 2.843,8 ms. O cabeçalho identifica Series S, DLSS Ultra Performance e Frame Generation desligada. O lançamento ainda incluía dois hashes em LEAVE_OUT. A carga autoral desta etapa executa todos os draws.

| Indicador no log | Valor | Escopo |
|---|---:|---|
| Frame médio da janela 3D mediana | 143,8 ms | Inclui espera e preparação |
| Preparação ativa | 63,2 ms/frame | Mediana das 15 janelas |
| Refreshes / etapas nas listas | 22,0 / 35,1 ms/frame | Medianas, com sobreposição à preparação |
| Tradução THIN | 679,2 ms/frame | Soma entre workers, na amostra temporal mais próxima de cada janela 3D |
| Ocupação estimada da fila GPU | 78% | Mediana pelo mesmo pareamento, sem contadores de ocupação de shaders |
| Working set / private bytes máximos | 12.082 / 19.301 MiB | Medidas do processo, com sobreposição |
| Mínimos de RAM física / commit disponíveis | 235 / 271 MiB | Sistema |
| Uso não local / orçamento perto do OOM | 7.508 / 7.385 MiB | DXGI do processo, 1,26 s antes da primeira falha |
| Criações / reúsos experimentais de budgets | 13.981 / 0 | Última leitura cumulativa, pool desligado |

O pareamento pelo timestamp mais próximo teve desvio máximo de 13,6 ms para THIN e 12,3 ms para ocupação. A seleção reproduz o FPS e a preparação da análise preliminar, com diferenças para os 663,2 ms e 75% preliminares. As 33 leituras de memória mostram o staging chegar a 25 blocos, 1.600 MiB de backing, 52 MiB ativos, 59 MiB livres e 1.487 MiB em quarentena na amostra das 09:29:44 UTC. Nesse instante havia 366 MiB de RAM e 1.226 MiB de commit disponíveis. Working set, private bytes, staging e DXGI não local não podem ser somados.

Às 09:29:45,646 e 09:29:45,658 UTC, o caminho `Host::transfer_allocation` registrou `0x8007000E` em uploads de 67.108.864 bytes. Logo depois o bake de decoração registrou que adiou o upload. Às 09:29:49 havia 384 MiB de backing, 255 MiB em quarentena e 2.471 MiB de commit livres. O contador de falhas subiu de zero a duas e o de snapshots liberados chegou a 103.429.166 bytes. O log termina com suspensão e sem device removal registrado. A camada já impõe um intervalo após OOM e só tenta uma segunda alocação em `recover_transfer` quando recupera capacidade ociosa. Falta um ID de tentativa para atribuir ambas as linhas à mesma requisição. Não havia evidência para relaxar fences, suprimir a recuperação ou descartar dados de um bake obrigatório. As medições excederam os limites de segurança para repetir o cenário natural; os benchmarks automatizados usam pressão limitada.

Às 09:29:08 UTC o Streamline registrou que não observou `presentCommon()`, necessário para a sua própria coleta de recursos aposentados. O caminho `streamline::present_hooked` prevê esse caso quando a apresentação não passa pelo proxy. O log não quantifica os bytes retidos pelo plugin. A verificação de três avaliações DLSS no CLI confirma o funcionamento básico. Uma captura longa com telemetria da apresentação ainda é necessária para saber se a retenção no Streamline contribuiu para as falhas de alocação.

O log anterior da Etapa 07 examinava 51 janelas 3D de um lançamento anterior, média de 9,81 FPS, preparação mediana de 42,3 ms e 92% de ocupação estimada. O log atual tem outra amostra, modo de DLSS e trajetória de memória. Ambos usaram escalonamento convencional com oito workers e políticas experimentais desligadas. A diferença entre as médias é descritiva.

## Inventário das políticas

Os nomes das tabelas têm prefixo `VICTORY_`. O padrão indicado é o do runtime antes das configurações de `play`. O cabeçalho do log registra as opções enviadas. As linhas de gráficos e paralelismo a cada cinco segundos confirmam o estado lido e os workers iniciados. O runner testa um processo novo por configuração porque várias leituras ficam em `OnceLock`. No launcher `play`, opções de desempenho soltas no ambiente pai são limpas. A escolha manual de baixo nível é feita com `--set NOME=VALOR`. ADAPTER é uma das exceções preservadas.

| Opção | Padrão e valores | Caminho, evidência e risco |
|---|---|---|
| ADAPTIVE_MEMORY | 0, liga com 1 | Etapas 02–02.2. Limita admissão especulativa e estoques ociosos. Sob pressão há trade-off entre memória, idade de requisições e churn. Independente de RESIDENCY. Experimental. |
| RESIDENCY | 0, liga com 1 | Etapas 06–06.2. Consulta orçamentos DXGI, cria UPLOAD inicialmente residente e devolve staging com prova de conclusão. Pode transferir custo à criação ou adiar admissão. Experimental. |
| CARD_BUDGET_POOL | 0, liga com 1 | Etapa 07. Pool privado, 32 budgets, com expiração e trim. Requer listas recicladas, INDIRECT_CARD_BUDGET e suporte a WriteBufferImmediate. Mede também o backing retido. Experimental. |
| CARD_CREATE_RESIDENT | 0, liga com 1 | Etapa 07. UAVs de heap DEFAULT criados residentes. Evita a chamada explícita com WAIT_RESIDENT ativo, preserva mapped(). Não elimina o compromisso de memória. Caudas variáveis. Experimental. |
| PSO_COALESCE | 0, liga com 1 | Etapa 07. Concorrência por chave em biblioteca nativa. Sem biblioteca ou no caminho de static samplers, não coordena builds. Menos compilações concorrentes podem reduzir temporários. Cache quente pode introduzir espera. Experimental. |
| SCHEDULING_POLICY | conventional, balanced, auto | Etapa 05. Balanced altera colocação/prioridades segundo topologia. Auto também dimensiona pools. Menos workers podem reduzir contenção ou deixar a fila sem alimentação. Experimental. |
| THIN_THREADS | 8 em convencional/balanced, topologia em auto. Inteiro limitado a 1–32 ou auto | Requer THIN e fila de submissão. Override explícito prevalece sobre dimensionamento por política. Altera pilhas, concorrência e tempo de tradução. |
| THIN, ASYNC_SUBMIT | Ambos 0 no runtime, THIN=1 no play. Ligam com 1 | THIN já solicita a fila; ASYNC_SUBMIT=1 isoladamente não habilita tradução paralela. Referências de listas permanecem vivas até a execução. Etapas 01/04/05. |
| THIN_CHUNK, JOIN_PARTS | 2.048 palavras, 256–16.384. JOIN_PARTS inteiro ≥1, padrão 1, play 8 | Granularidade da tradução e agrupamento da submissão são independentes. Menos locks pode significar maior espera por lote. Etapas 04/05. |
| FAST_CORES, HELPER_PRIORITY | Nível de afinidade padrão 2. Prioridade ausente ou −2…2, play 1 | Atuam sobre threads específicas. Afinidade depende de topologia e de CPU sets disponíveis; ganhos dependem de concorrência. Etapa 05. |
| PIPELINE_WORKERS, DSTORAGE_WORKERS | PSO explícito 1–64, default proporcional a CPUs/RAM/política; I/O inteiro positivo, padrão CPUs lógicas | Mais compiladores ou leitores concorrentes aumentam pressão de RAM e disputa por CPU. Escalação de THIN não controla esses dois pools. Etapas 01/05. |
| TEXTURE_POOL, POOL_SMALL, RIPE_BLOCKS | Pool e texturas pequenas ligados salvo 0. Estoque padrão 12 blocos, inteiro ≥0. Play 1/0/0 | Blocos maiores amortizam criação e retêm backing. Reserved ignora o pool de placed após a correção 01. Manter estoque zero elimina preenchimento antecipado. |
| LEVELS_ON_DEMAND, LEVELS_MIN_KB | 0, liga com 1; piso padrão 1.024 KiB, mínimo 64 KiB | Requer suporte de tiled resources e textura elegível. Consome tiles conforme mips usados. Etapas 01/03 protegem publicação e coerência. |
| TEXTURE_ROOM_PERCENT, CARD_ROOM_FOR_TARGETS_MB | Percentual explícito limitado a 50–97, referência 90; reserva padrão 3.072 MiB, teto 8.192 | Orçamento efetivo limita admissão. Valores muito restritivos atrasam texturas; permissivos podem elevar uso não local. Histórico atual 78% / 1.600 MiB. |
| CARD_BUFFERS_MB, CARD_BUFFERS_MIN_MB, CARD_BUFFERS_MIN_KB, MEMORY_CARD_MB | MiB inteiros, limites de mirrors dependem do orçamento local; para orçamento ≤12 GiB, 16/512 MiB (mín/máx). Override positivo em KiB tem precedência sobre MIN_MB. MEMORY_CARD_MB padrão 4.096 | Mirrors locais reduzem acessos pelo barramento, competem com texturas/RT e podem ter um twin. No log, 768 MiB de limite, mínimo 64 KiB. Etapas 01/04. |
| SLOT_EVICT, ALLOCATOR_TRIM, BUDGET_PACK | Desligados sem pedido, play 1/1/1. Liga com 1 | Liberam slots frios, expiram allocators ociosos e empacotam a parte mapeada do budget. A parte UAV local tem estado próprio. Ganhos de memória dependem de fence, idade e churn. |
| INDIRECT_CARD_BUDGET, LIST_POOL | Ligados salvo 0 | Orçamento UAV privado e reciclagem de listas. Desligar um desses caminhos reduz ou elimina a oportunidade do novo pool de budgets. |
| RELAY, BURY_LAG | Relay 0/1/2, padrão normal 2, play 2; lag inteiro de submissões, padrão 16 em RAM limitada e 64 nos demais | Etapas 05/06.1. Devolução progressiva de recursos concluídos preserva lag e fences. Mudar o lag envolve risco de lifetime e retenção. |
| BUFFERS_AHEAD, WAIT_RESIDENT | Até 16.384, padrão 4.096; espera ligada salvo 0 | Antecipação usa backing mesmo sem uso; os experimentos fixaram antecipação em zero. WAIT_RESIDENT controla o caminho de criação não residente e MakeResident. Etapas 05–07. |
| CARD_STEPS, PLACED_READS, SOFT_VIEWS | Steps 0/1/2, play 2; placed reads opt-in 1; soft views 1/pool/copies, play copies | Variantes de cópia e mapeamento. Requerem dependências e barreiras corretas. Alteram transferências e backing CPU/GPU. Etapas 01/04/05. |
| TEXSPK_PASS_MS, FRESH_OPEN | Janela positiva, teto 1.000 ms, play 8; fresh-open ligado salvo 0 | Reuso temporal de passagens de textura e listas já abertas. Relacionados a custo de preparação e retenção. Etapas 01/03/04. |
| CARD_SPANS, GPU_TIMING | Spans opt-in 1, timing diagnóstico por presença da variável | Medem timestamps/submissões. O modo de timing pode serializar a execução; presença de GPU_TIMING=0 também pode mudar o caminho. Etapas 04/07. |
| ADAPTER, LEAVE_OUT | Substring de nome ou seleção por hardware; lista de hashes hexadecimais de 16 caracteres | Adaptador seleciona onde se mede orçamento. LEAVE_OUT muda a imagem e não entra em nenhuma seleção desta etapa. UPCHECK citado historicamente é módulo/teste; o leitor real atende UPCOPY_CHECK=1 no build de diagnóstico. |
| WIDE_THREADS, LAND_THREADS, UNDER_THREADS, VIEW_THREADS | WIDE 1–32, default 3/8 das CPUs lógicas limitado a 2–8. LAND 1–16, default CPUs/4 limitado a 1–4. UNDER e VIEW 1–16, defaults 6 e 4 (6 para records). | A política auto dimensiona as quatro famílias; override numérico vence. O log confirmou 4 wide, 3 land, 6 under, 6 records e 4 views. Alteram filas, pilhas e concorrência na submissão. |
| LATE_WAIT, CUT_WAITS, SPLIT_WAITS | LATE_WAIT 0/1/2/3, relay sem override solicita 3. Corte/split ligados salvo 0, dependem de waits. | A fila exigida por THIN pede apresentação livre no estágio 3 e cortes ativos. O ensaio de cena usa RELAY=2 e LATE_WAIT=3 em todos os perfis. |
| STAGED_ASK_ALL | 0, liga com 1 | Etapa 03. Consulta o Windows para todas as texturas staged em vez de limitar consultas às páginas relevantes. Útil para diagnóstico, custo adicional de CPU. |

As melhorias estruturais de deduplicação/aging da fila de texturas, índices de intervalos, skips de refresh, coalescing de mapped(), esperas dirigidas e aposentadoria progressiva das Etapas 03–06.1 integram ambos os lados das comparações. Variar um perfil não as desliga. As tabelas com valores históricos, combinações das configurações do launcher e casos de integridade estão nos relatórios [01](ETAPA-01-DIAGNOSTICO.md), [02](ETAPA-02-GERENCIAMENTO-MEMORIA.md), [02.1](ETAPA-02.1-VALIDACAO.md), [02.2](ETAPA-02.2-ESTABILIZACAO.md), [03](ETAPA-03-STREAMING-TEXTURAS.md), [04](ETAPA-04-OTIMIZACAO-CPU.md), [05](ETAPA-05-PARALELISMO.md), [06](ETAPA-06-RESIDENCIA-MEMORIA.md), [06.1](ETAPA-06.1-REGRESSOES.md), [06.2](ETAPA-06.2-RESIDENCIA-PAGINACAO.md) e [07](ETAPA-07-PIPELINE-GRAFICO.md).

## Cargas controladas e integridade

Foram 16 processos com o próprio CLI preservado da Etapa 07, P0 a P7 e a ordem inversa. O comando `upscaler-check --device --output 1280x720` executou DLSS Quality três vezes por processo sobre texturas de teste do projeto, com Frame Generation desligada. O resultado de GPU e a conclusão do Streamline foram exigidos pelo monitor. Essa verificação confirma que o CLI funciona nos oito ambientes. Esse subcomando não exercita todos os caminhos de admissão e de tradução de um título.

Outros 26 processos usaram o mesmo libtest release da Etapa 07 para isolar staging, buffers, PSOs e escalonamento. O fixture antigo de CPU também faz comparações internas com números de workers fixados. A contagem de workers efetivamente iniciados foi verificada na nova cena. Seguiram-se 44 processos de cena integrada com o mesmo libtest release que contém o novo fixture. Em cada processo, as cinco políticas são lidas dos respectivos componentes e o número de workers vem do pool THIN iniciado. As leituras correspondem à matriz solicitada. Os dois executáveis preservados e o fixture integrado exercem caminhos diferentes.

A cena procedural apresenta em uma janela DXGI de 256 × 128 com flip-discard e Present(0). Por frame grava oito listas traduzidas nos workers reais, 2.048 draws de triângulos, oito dispatches em budgets distintos e oito consultas de PSO com descritor tipado. Faz upload de uma a oito fatias de textura por frame, alternadamente em grupos de 16 frames, com 128 KiB por fatia. Emite timestamps D3D12 na fila, lê a textura final, verifica os 131.072 bytes, as quatro bandas de cada pixel e o resultado dos oito dispatches antes da publicação. O recurso de staging só recebe reciclagem antecipada depois da fence confirmada. A imagem esperada combina fundo variável com sobreposição branca recortada. O framebuffer integral foi conferido em todas as 112 apresentações por execução, inclusive nas 12 de aquecimento.

Nos 100 frames medidos de cada processo, FPS é o número de apresentações com S_OK dividido pelo tempo de parede. P50/P95/P99 são percentis por posto e 1% low é o inverso da média do 1% mais lento (um frame nesta amostra). O tempo de preparação inclui alimentação e espera pelos tradutores até o envio. THIN mede a soma de microssegundos de trabalho dos workers. Os timestamps de GPU abrangem a transferência, os draws, os dispatches e a cópia para readback na fila direta. O intervalo entre apresentações inclui também a validação de pixels, a fence e Present. O compositor e a taxa física do painel limitam quantas imagens chegam à tela. Esta carga pequena e síncrona mede produção de frames corretos; o mundo do título tem geometria, shaders, resoluções e lifetimes diferentes.

A sentinela exige duas leituras de GPU ≤5% antes de cada execução, RAM livre ≥4 GiB e commit livre ≥6 GiB. Acompanha RAM, commit, processo e orçamentos não locais a cada ~25 ms. Interrompe a carga ao atingir 90% do orçamento não local, commit <1.536 MiB, RAM <768 MiB por 3 s, OOM, device removal ou 10 s até concluir o fixture curto. Na cena, o mínimo observado de RAM/commit foi 6.915/15.612 MiB. Os maiores valores por processo de working set, private bytes, uso local e não local foram 257/332/12/170 MiB. A temperatura da GPU antes das passagens de cena ficou entre 38,84 e 42,84 °C. Os clocks observados variaram de 210 a 1.432 MHz. As séries alternadas contrabalançam parte da ordem térmica. Faltam temperatura da CPU e clocks por frame para garantir condições térmicas idênticas.

O primeiro piloto da cena foi recusado porque o modo de testes não inicia o relay por padrão. A correção no runner explicita o mesmo pré-requisito de THIN para todos os perfis. Uma tentativa de iniciar a série de confirmação também foi recusada pela pré-condição de GPU em repouso e foi repetida depois com os mesmos limites. Nenhum desses dois ensaios contribui para os resultados.

## Resultados individuais

P0 é a referência convencional com as cinco políticas experimentais desligadas. P1 a P5 ligam individualmente Adaptive Memory, Residency, Card Budget Pool, Card Create Resident e PSO Coalesce. P6/P7 escolhem o escalonamento balanced/auto. W4, W6, W8 e Wauto mudam apenas THIN_THREADS com escalonamento convencional. No i5-13420H, Wauto e P7 iniciaram quatro workers; P6 iniciou oito. A tabela informa ida e volta por perfil.

| Perfil | FPS apresentados | 1% low (FPS) | Frame P50 (µs) | P95 (µs) | P99 (µs) | Preparação P50 (µs) | GPU P50 (µs) | THIN acumulado (µs/frame) |
|---|---|---|---|---|---|---|---|---|
| P0 | 794,15 · 975,1 | 205,38 · 204,16 | 1147 · 1032 | 2230 · 1210 | 2809 · 1272 | 286 · 244 | 309 · 309 | 480 · 314 |
| P1 | 880,55 · 949,27 | 188,86 · 199,84 | 1096 · 1048 | 1349 · 1247 | 1405 · 1379 | 285 · 247 | 308 · 308 | 386 · 376 |
| P2 | 910,95 · 982,81 | 661,38 · 749,06 | 1115 · 1033 | 1385 · 1243 | 1467 · 1265 | 292 · 259 | 308 · 309 | 441 · 368 |
| P3 | 666,52 · 930,13 | 130,6 · 183,69 | 1248 · 1062 | 2215 · 1275 | 7595 · 1396 | 355 · 261 | 309 · 308 | 925 · 330 |
| P4 | 771,58 · 551,15 | 193,46 · 165,54 | 1225 · 1493 | 1737 · 3351 | 2092 · 4228 | 324 · 370 | 308 · 309 | 827 · 973 |
| P5 | 908,28 · 906,64 | 100,86 · 213,22 | 1013 · 1092 | 1249 · 1380 | 1492 · 1838 | 257 · 256 | 309 · 308 | 338 · 458 |
| P6 | 776,55 · 952,54 | 198,61 · 192,57 | 1216 · 1005 | 1830 · 1259 | 2884 · 1334 | 300 · 247 | 308 · 308 | 801 · 369 |
| P7 | 977,63 · 1003,99 | 205,47 · 211,95 | 1021 · 989 | 1222 · 1167 | 1368 · 1239 | 243 · 258 | 308 · 308 | 316 · 291 |
| w4 | 940,12 · 969,04 | 180,73 · 180,8 | 1028 · 994 | 1334 · 1207 | 1786 · 1260 | 248 · 239 | 309 · 309 | 318 · 317 |
| w6 | 1043,25 · 973,63 | 184,88 · 185,19 | 935 · 982 | 1180 · 1413 | 1243 · 1614 | 202 · 231 | 308 · 308 | 274 · 309 |
| w8 | 932,96 · 935,1 | 203,87 · 169,0 | 1064 · 1041 | 1298 · 1233 | 1679 · 1394 | 253 · 255 | 308 · 308 | 536 · 330 |
| wauto | 911,05 · 638,61 | 168,46 · 103,31 | 1023 · 1467 | 1437 · 2103 | 2085 · 2409 | 251 · 448 | 309 · 308 | 392 · 644 |

A carga de staging validou 192/192/384 cópias por processo em pressão fixa, variável e rajadas. P0 e P1 atingiram 128/128/256 MiB de backing e 120/120/240 MiB em quarentena. P2 e P1+P2 ficaram em 64/64/64 MiB de backing e zero em quarentena. A opção adaptativa, isolada ou acrescentada à residência, não trouxe economia incremental reproduzível nesse ensaio. P1 não entrou nos perfis.

No teste de 64 rodadas com novas listas, P0 criou 256 budgets e registrou 257 chamadas de residência nas duas passagens. P3 reduziu os números a 0/1 e o P50 de 2.033/2.021 para 1.171/1.132 µs. P4 manteve as 256 criações, baixou as chamadas a uma e apresentou P50 de 2.110/2.099 µs. P3+P4 obteve 0/1 e 1.209/1.226 µs. Na cena com listas reaproveitadas, P0 já tinha zero criações após o aquecimento. P3 trocou 800 budgets entre listas por passagem e registrou P99 superior a P0 nas duas passagens correspondentes, chegando a 7.595 µs. Não há justificativa para embutir P3 ou P4 no perfil.

No fixture frio de biblioteca, P0 criou 95 e 70 PSOs para 128 solicitações. P5 criou 32 nas duas passagens. No primeiro frame da cena, o caso de oito workers passou de oito criações para uma criação e sete cargas com P5. Nos 100 frames medidos, todos os perfis carregaram os 800 PSOs da biblioteca, sem criação adicional. P5 ainda introduziu esperas na chave quente. Não se observou uma melhoria consistente de cauda com P5. O JSON conserva os contadores e os tempos de cada processo.

## Combinações progressivas e comparação com o convencional

Residência foi o primeiro componente selecionado pela redução reprodutível de staging. A segunda série acrescentou quatro e seis workers individualmente. Em relação a P2, seis workers pioraram o P50 nas duas passagens. Quatro workers reduziram o trabalho acumulado de tradução e o P99, mas aumentaram o P95 nas duas passagens dessa série.

| Perfil | FPS apresentados | 1% low (FPS) | Frame P50 (µs) | P95 (µs) | P99 (µs) | Preparação P50 (µs) | GPU P50 (µs) | THIN acumulado (µs/frame) |
|---|---|---|---|---|---|---|---|---|
| P0 | 858,63 · 917,15 | 191,68 · 164,37 | 1112 · 1039 | 1458 · 1399 | 1626 · 1741 | 317 · 254 | 309 · 307 | 442 · 381 |
| P2 | 892,93 · 936,75 | 481,23 · 557,72 | 1128 · 1078 | 1437 · 1277 | 1934 · 1651 | 291 · 281 | 309 · 308 | 490 · 521 |
| res4 | 932,75 · 940,93 | 616,9 · 648,51 | 1082 · 1067 | 1465 · 1404 | 1617 · 1542 | 276 · 265 | 309 · 309 | 384 · 378 |
| res6 | 845,65 · 638,11 | 499,25 · 349,77 | 1169 · 1494 | 1600 · 2507 | 1794 · 2578 | 313 · 399 | 308 · 309 | 638 · 916 |

Na confirmação, `respolicy` acrescenta SCHEDULING_POLICY=auto a P2. No Nitro, isso também inicia quatro workers THIN e permite dimensionar os outros pools pela topologia. As duas passagens de respolicy tiveram menor P99 que P2 e mantiveram o staging em 64 MiB. Wauto e P7 podem começar com o mesmo número de workers THIN e diferir nas afinidades e nos outros pools.

| Perfil | FPS apresentados | 1% low (FPS) | Frame P50 (µs) | P95 (µs) | P99 (µs) | Preparação P50 (µs) | GPU P50 (µs) | THIN acumulado (µs/frame) |
|---|---|---|---|---|---|---|---|---|
| P0 | 892,81 · 948,93 | 115,78 · 209,16 | 1093 · 1016 | 1266 · 1317 | 1401 · 2066 | 258 · 243 | 309 · 308 | 520 · 438 |
| P2 | 827,6 · 995,17 | 527,15 · 612,37 | 1208 · 1030 | 1677 · 1273 | 1897 · 1393 | 323 · 263 | 308 · 309 | 644 · 377 |
| res4 | 925,71 · 977,95 | 539,08 · 540,25 | 1091 · 1026 | 1459 · 1302 | 1839 · 1521 | 270 · 267 | 309 · 309 | 426 · 335 |
| respolicy | 970,59 · 977,76 | 576,7 · 618,43 | 1051 · 1047 | 1267 · 1316 | 1534 · 1378 | 274 · 270 | 309 · 309 | 343 · 335 |

O último A–B–B–A comparou diretamente P0 e a combinação selecionada para BALANCED.

| Perfil | FPS apresentados | 1% low (FPS) | Frame P50 (µs) | P95 (µs) | P99 (µs) | Preparação P50 (µs) | GPU P50 (µs) | THIN acumulado (µs/frame) |
|---|---|---|---|---|---|---|---|---|
| P0 | 937,09 · 877,66 | 119,96 · 172,15 | 1040 · 1083 | 1294 · 1786 | 1951 · 2119 | 260 · 266 | 308 · 308 | 342 · 568 |
| respolicy | 909,18 · 1002,03 | 400,32 · 754,72 | 1070 · 1019 | 1425 · 1268 | 2012 · 1310 | 282 · 258 | 309 · 308 | 344 · 312 |

Na ordem das colunas de ida e volta, o pico por processo de private bytes foi 298/302 MiB em A e 217/215 MiB em B. DXGI não local foi 166/170 e 103/102 MiB, respectivamente. O pico local foi 12 MiB em todos os quatro processos. O staging passou de 128 MiB de backing e 70 MiB em quarentena para 64 e zero, respectivamente. Nos 100 frames medidos as chamadas explícitas de residência caíram de uma para zero, ou 0,01 para 0 por frame. O P99 passou de 1.951 para 2.012 µs na ida e de 2.119 para 1.310 µs na volta. O 1% low melhorou nos dois pares. Esse resultado sustenta testar o perfil por sua memória e pelo pior frame nessa carga. O sinal da diferença no FPS médio e no P99 variou entre as passagens.

## Perfis do launcher

Usar `victory play <executável-autorizado> --performance-profile balanced`. Os nomes são aceitos também em maiúsculas. A precedência é configurações internas de play, perfil, menu salvo e, por último, opções explícitas `--set`. Um valor vazio salvo no menu remove o valor anterior. O restart do menu preserva o pedido, inclusive AUTO. A escolha entra no cabeçalho de switches como `VICTORY_PROFILE_SELECTED` nos perfis pedidos explicitamente, e as linhas de cinco segundos continuam registrando as políticas efetivamente lidas. Voltar a `--performance-profile conventional` ou omitir a opção restaura a composição anterior, respeitando as escolhas explícitas do usuário.

| Perfil | Políticas aplicadas | Evidência e alcance |
|---|---|---|
| CONVENTIONAL | Nenhum override do perfil | Padrão. Preserva as escolhas existentes no play, menu e linha de comando. |
| LOW | RESIDENCY=1 | Candidato para 4 GiB/16 GiB. A política foi exercitada em 6 GiB e com pressão controlada. O hardware físico de 4 GiB permanece experimental. |
| BALANCED | RESIDENCY=1 e SCHEDULING_POLICY=auto | Melhor compromisso de memória e pior frame observado na matriz do Nitro. O título ainda precisa de ensaio pareado. 8 GiB/24 GiB permanecem extrapolação. |
| PERFORMANCE | SCHEDULING_POLICY=auto | O dimensionamento em P7 apresentou P99 menor que P0 nas duas passagens isoladas. Aplicação em CPUs maiores e GPUs de 8–12 GiB/32 GiB RAM é experimental. |
| AUTO | Resolve LOW, BALANCED, PERFORMANCE ou CONVENTIONAL uma vez por lançamento | Considera a memória real e o adaptador escolhido pelo backend. O fallback conservador também se aplica a topologia desconhecida. |

A seleção usa o mesmo seletor DXGI do backend, respeita ADAPTER e consulta RAM total/livre, commit livre, memória dedicada, orçamento e uso local do adaptador, FL12_0 e topologia física/lógica com classes de eficiência. Hardware sem dados, memória dedicada abaixo de 2 GiB, orçamento esgotado, RAM livre abaixo de 4 GiB ou commit abaixo de 6 GiB levam ao convencional. BALANCED requer pelo menos 15 GiB de RAM física, classe nominal de 6 GiB de VRAM, orçamento local ≥4 GiB, folga local ≥2 GiB e pelo menos quatro núcleos físicos. PERFORMANCE requer ≥30 GiB de RAM, classe de 8 GiB, orçamento ≥7 GiB, folga local ≥4 GiB, seis núcleos rápidos e ≥8 GiB de RAM disponível. O restante com dados suficientes segue LOW. A classificação nominal de VRAM admite 256 MiB de reserva, sem alterar orçamento nem uso informados pelo DXGI. O primeiro teste de AUTO expôs que a GPU de referência foi anunciada com 6.001 MiB pelo driver. O corte exato de 6 GiB selecionava LOW indevidamente. Um teste de fronteira passou a cobrir esse valor.

## Limites do hardware e trabalho posterior

Na execução interativa recente, a etapa de preparação ativa foi o maior trecho diretamente medido que, sozinho, se aproxima do orçamento de 15 FPS e excede o de 20, 25 e 30 FPS. As cópias da preparação custaram 26,7 ms/frame na mediana e os refreshes 22,0 ms/frame. Essas parcelas se sobrepõem. A CPU trabalhou sob escassez de RAM e commit, com mais de 7 GiB de memória de GPU não local. O log não mede I/O de paginação nem o tempo exato que GPU e CPU aguardam mutuamente.

| Marco real | Orçamento | Diferença para a janela mediana de 143,8 ms |
|---|---:|---:|
| 15 FPS | 66,7 ms | 77,1 ms |
| 20 FPS | 50,0 ms | 93,8 ms |
| 25 FPS | 40,0 ms | 103,8 ms |
| 30 FPS | 33,3 ms | 110,5 ms |

Para 30 FPS, só a preparação de 63,2 ms precisaria economizar cerca de 29,9 ms ou sair do caminho crítico em proporção equivalente. As diferenças da tabela são cortes necessários. A fração recuperável ainda é desconhecida. O relógio de GPU, o trabalho acumulado nos workers e a economia de chamadas não sustentam uma previsão de 30 FPS para esse título no hardware de referência.

Para a Etapa 09, a prioridade é medir em conteúdo autorizado o convencional e BALANCED na mesma trajetória, resolução, estado de cache e aquecimento, encerrando antes de OOM. Correlacionar por frame os passos de refresh/cópia, a produção de listas, a fence de consumo e os atrasos da apresentação. Se o trecho serial continuar dominante com memória estável, a mudança arquitetural a avaliar é preparar intervalos modificados antes da submissão, com versões verificadas no consumo e mantendo a publicação e a fence obrigatórias. Se a pressão persistir, atribuir o backing de upload a cada produtor e relacionar retries à requisição antes de alterar a política. Não houve medição interativa nova do título nesta etapa.


## Verificação do executável e reprodução

O executável entregue é `target/release/victory.exe`, versão 0.1.0, SHA-256 `A1C3F3DEE0FDF3AC2AD881BEDFBB311F86C86FC353C97BCD13208A3B4CF3F863`. A revisão-base identifica a main. O hash identifica os bytes com as alterações locais das Etapas 07 e 08.

O teste de ponta a ponta lançou um PE autoral por `victory play` seis vezes com diretórios de configuração temporários. O programa registrou as variáveis recebidas. CONVENTIONAL deixou os switches livres, LOW ligou residência, PERFORMANCE selecionou escalonamento auto e BALANCED aplicou ambos. AUTO resolveu BALANCED na RTX 3050 Laptop com 6.001 MiB dedicados, 5.233 MiB de orçamento local e 8 núcleos físicos/12 threads. Na sexta execução, `--performance-profile balanced --set VICTORY_RESIDENCY=0` desativou residência e preservou o escalonamento auto. Todas as seis saíram com código zero.

Para repetir a comparação na raiz do checkout, o primeiro comando usa o arquivo de testes preservado. O segundo repete a verificação de DLSS. Os últimos comandos compilam o novo fixture e executam a ordem convencional–BALANCED–BALANCED–convencional. O monitor deste ensaio requer os contadores do Windows e o `nvidia-smi` no PATH. Os logs de repetição usam os nomes por série de `target/stage08-results`. Preserve os dados anteriores antes de repetir na mesma pasta.

```powershell
python scripts/bench-stage08.py target/stage08-results/etapa07-tests.exe isolated
python scripts/bench-stage08.py target/stage08-results/etapa07.exe cli P0 P1 P2 P3 P4 P5 P6 P7
$build = cargo test --release -p victory-gpu --lib --no-run --message-format=json | ForEach-Object { $_ | ConvertFrom-Json }
$fixture = ($build | Where-Object { $_.target.name -eq 'victory_gpu' -and $_.profile.test -and $_.executable } | Select-Object -Last 1).executable
python scripts/bench-stage08.py $fixture scene P0 respolicy --series paired
```

As 86 passagens válidas estão no arquivo local `target/stage08-results/comparativos.json`. Os registros brutos por processo e a configuração constam no mesmo diretório. Os testes de bancada aplicaram os switches resolvidos a cada processo. O teste posterior com o CLI final verificou a seleção desses switches pelo perfil.

## Validação automatizada

| Comando | Resultado no Windows de referência |
|---|---|
| `cargo check --workspace` | Passou |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 527 passaram, 49 ignorados |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 580 passaram, 49 ignorados |
| `cargo test --workspace -- --test-threads=1` | 1.200 passaram, 62 ignorados, zero falhas na execução sequencial |
| `cargo clippy -p victory-gpu --all-targets` | Passou |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Passou |
| `cargo xtask policy` | Passou |
| `cargo build --release -p victory` | Passou. O MSVC emitiu uma mensagem de criação de .lib/.exp classificada pelo Rust como warning |

Os totais do workspace excluem as linhas de subprocessos filtrados para evitar dupla contagem. Os benches marcados como ignorados nas suítes comuns foram chamados individualmente quando indicados na matriz. A primeira tentativa no lote final de validação do workspace retornou 101 com LNK1104 ao tentar gravar o executável de teste victory-shader, em uso pela passagem anterior. Depois que a anterior terminou, o mesmo comando terminou com código zero. O teste do workspace também registrou mensagens de criação de .lib/.exp do linker. Os logs das duas tentativas estão em `target/stage08-results/final/workspace.txt` e `workspace-retry.txt`.
