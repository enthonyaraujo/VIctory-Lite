# Etapa 10 — Sincronização, comparações e readbacks

## Baseline e decisão

O checkout inicial era a main em `26ecef0`, alinhada à referência local origin/main. Somente os launchers pessoais estavam fora do índice. Antes da primeira compilação, o executável release da Etapa 09 foi conferido e copiado para `target/stage10-results/etapa09.exe`. SHA-256 `366295EEC3FC8A59AF3D9D8F771FAEA2902DBD1F7EEF9B4F08BB821B3701653D`.

O experimento de produção `VICTORY_READBACK_BATCH=1` une comandos de cópia adjacentes dentro de uma única lista de readback. O padrão é desligado, inclusive no perfil BALANCED. A mudança aplica-se à coleta assíncrona pelo relay e ao caminho síncrono de `Host::card_back`. Cada consumidor continua recebendo os mesmos bytes sob a mesma fence. A segunda parte do experimento permite ao relay dispensar a espera por evento quando o trabalho independente já ocupou todo o intervalo até a conclusão observada da fence de fetch.

## Diagnóstico e dependências

A referência interativa é o PID 12308 da Etapa 09. As 29 janelas com pelo menos 1.000 draws têm frame mediano de 85,8 ms, 30,4 ms ativos de preparação, 9,0 ms de cópias na preparação e 13,0 ms no campo «copying back». Na telemetria do relay mais próxima de cada janela, as medianas foram 55,4 ms aguardando a GPU sem trabalho para publicar, 8,0 ms no fetch e 18,8 ms no conjunto das operações de landing. São timers com limites e janelas distintos. Tempo em que o relay espera sem consumidor bloqueado não é atraso equivalente na apresentação.

Foram observados 319 pedaços aterrissados na janela mediana, dos quais 288 continham pelo menos um byte novo. Das 2.794 páginas examinadas, 1.369 continham alteração. Houve 139 passes de hash sobre 210 pedaços e 298 passes de comparação por frame na mediana. Os indicadores de MB pedidos duas vezes e de pedaços já recebidos tinham mediana zero. A telemetria histórica não registra a sequência de offsets com identidade de cada fonte. A fração de cópias contíguas, e a fração de comparações entre gerações realmente idênticas no título, continuam desconhecidas.

| Classe e produtor | Consumo e limite de adiamento |
|---|---|
| Imediato, cópia explícita de textura para memória de CPU | `list.rs` grava o CopyTextureRegion com footprint apropriado e anota o destino em `HostList::defer_read_back`. Após a lista terminar, `read_backs` mapeia o buffer e publica cada linha com o pitch do destino antes dos sinais e escritas de fim de pipe que anunciam os dados. |
| Posterior, textura de shader com representação em memória do título | `texback::Target` retém a cópia e o ticket da alocação. `record` captura os subrecursos. Após a fence, `land` verifica o ticket sob a proteção do mapeamento, preserva bytes não cobertos e converte o layout. Release, substituição ou remap invalidam o destino. A CPU convidada pode ler diretamente a memória. Adiar até a primeira leitura exigiria interceptar todas as formas de consumo. |
| Parcial, shaders escrevendo mirrors em memória local | `card_before` ordena e une intervalos por shadow, reserva slots do ring e insere as barreiras e o compare na lista. Quando a fence produtora termina, `relay_land` usa os resultados para selecionar pedaços. `land::ordered` trata sobreposição e ordem de publicação. A coleta por COPY pode precisar de pedaços inteiros para `torn::Check`. O relay executa outras mesclagens antes de aguardar a fence específica de fetch. |
| Parcial, memória acessível pela CPU | `hand_back` e `shadow::find_all` já agrupam intervalos sobrepostos, comparam os dados contra snapshots e preservam escritas intervenientes. O write watch delimita alterações de CPU. Reaproveitar o resultado de outro intervalo exigiria provar identidade e ausência de escritas de ambos os lados. |
| Potencialmente redundante | Dois CopyBufferRegion sequenciais com a mesma fonte, destino e offsets contíguos permitem uma única chamada. Uma espera por uma fence cujo valor já foi alcançado também é dispensável. Em ambos os casos a prova é local à operação. |

O trabalho mantém a distinção entre fila gráfica, fila compute, fila copy e espera da CPU. PIPELINE/THIN produz listas antes da submissão. Readback depende da última escrita do recurso. A publicação pode impedir o progresso de um consumidor mesmo quando uma fila distinta poderia executar trabalho. A fila ocupada em 96% das amostras não informa a distribuição entre ALU, barreiras, movimentação e paginação.

## Oportunidades e intervenção selecionada

| Prioridade | Evidência, risco e custo |
|---|---|
| 1. Reduzir comandos e esperas na coleta | Centenas de pieces por frame e tempo mensurável de fetch. Unir sem reordenar permite medir um ganho potencial com estado constante, sem backing adicional. Uma checagem de conclusão é suficiente para o evento de uso exclusivo do relay. |
| 2. Comparações repetidas na GPU | A contagem é alta, mas a mesma faixa após uma nova escrita pode exigir nova comparação. Os passes de observação e de publicação também atualizam hashes de maneira distinta. A Etapa 04 já une intervalos e a implementação já agrupa rehashes adjacentes. A medição atual não justifica um cache persistente. |
| 3. Postergar o retorno até consumo de CPU | Potencial alto, evidência incompleta. Trapping das leituras, escritas por alias, bottom-of-pipe e invalidações mudariam o contrato. Há risco de leitura antiga e de crescimento da fila de buffers. |
| 4. Mover todos os fetches para COPY | O caminho de relay já suporta uma fila dedicada, dependências entre filas e verificação de peças em trânsito. Deslocar tudo exigiria demonstrar que mais waits entre filas custam menos que a sobreposição obtida. |

O novo gravador mantém apenas um intervalo pendente na pilha. Une dois pedidos somente quando a interface ID3D12Resource é a mesma, os dois offsets são contíguos e as somas cabem em u64. Um buraco, sobreposição de destino, mudança de recurso ou fim da lista fecha o comando. Há um único destino por chamada. O plano original continua retendo as referências e orientando cada merge. Não há cache entre frames, consulta por endereço convidado, cópia de bytes extras, fila adicional nem reutilização de resultados por igualdade de hash.

Nas duas rotas do relay o retorno da espera e o valor final passam a ser verificados antes de publicar. O valor reservado para device removal interrompe o fluxo. A política experimental consulta a fence privada do produtor após o trabalho independente e pode evitar registrar um evento já satisfeito. A rota convencional mantém a espera validada. A ordem signal → trabalho independente → confirmação → publicação e o controle de reutilização do allocator são preservados.

## Telemetria e método

A linha agregada de telemetria gráfica (~5 s) inclui os contadores cumulativos abaixo. Para obter taxas, subtrair duas leituras e dividir pelo número de frames do mesmo intervalo.

- `readback_ranges_commands_bytes_total` conta intervalos entregues ao gravador de fetch, comandos gravados e soma dos bytes. A diferença entre os dois primeiros é o número de comandos agrupados. Os bytes economizados por esse mecanismo são zero.
- `readback_fence_ready_waits_us_total` conta retornos por fence já concluída, chamadas à espera validada e microssegundos de parede nessas chamadas do relay. O tempo inclui registro e confirmação do evento. O contador de retorno rápido só cresce com a política ativa.
- `texture_readback_requests_recorded_completed_published_stale_bytes_total` conta tentativas de gravação texback, operações gravadas, resultados entregues a land depois da conclusão da GPU, publicações concluídas, resultados descartados por ticket inválido na aterrissagem e bytes publicados. Uma gravação pode ainda estar em voo ou pertencer a uma lista nunca submetida. A diferença de totais não é profundidade de fila. O campo texture_readback_live_peak_count_bytes mede contagem atual/pico e bytes atuais/pico dos buffers mantidos pelas listas desde a gravação até seu reset ou destruição, inclusive depois da publicação. Essas medidas podem se sobrepor à memória DXGI.
- `compare_input_merged_candidates_total` conta intervalos declarados antes e depois da união existente por shadow, antes da admissão do compare. O contador preexistente de passes relata dispatches gravados. A mudança não reutiliza resultados de comparação. A profundidade do novo algoritmo é um registro local. Para filas assíncronas e buffers em voo, continuam valendo os contadores do relay, aposentadoria e staging das etapas anteriores.

## Bancada D3D12

O fixture compartilhado oferece uma variante em 1920 × 1080 com 4.096 draws, oito listas THIN, verificação de todos os pixels, textura dinâmica e staging em rajadas de 128 KiB a 1 MiB. Um upload persistente de imagem só volta a ser escrito após o frame anterior. A cobertura dos draws permanece deliberadamente limitada. O segundo shader calcula um padrão de xadrez a partir da posição do pixel. As gerações de shader alternam a cada 50 frames. Cada processo aquece 12 frames e mede 400. P50/P95/P99 usam posto e 1% low usa a média dos quatro piores intervalos. A bancada contabiliza 829.440.000 pixels nos frames medidos por execução.

O buffer secundário de 128 KiB alterna 64 e 256 pedidos de 256 bytes, com lacunas a cada 16 pedaços. O primeiro consumidor confere os intervalos no estado anterior ao compute. O segundo verifica a palavra escrita pela compute e todos os bytes vizinhos após o readback na COPY. O mesmo armazenamento é sobrescrito com um padrão diferente a cada frame. As listas, estados, barreiras e fences são iguais entre os braços de uma série. A pressão variável é simulada sem tentar reproduzir a exaustão de RAM da sessão interativa.

A/B usam o backend da Etapa 09 compilado com o novo fixture antes das alterações de produção. O executável de jogo arquivado não expõe fixtures libtest. A usa CONVENTIONAL e B usa BALANCED. C/D usam o candidato com BALANCED, respectivamente com o agrupamento desligado e ligado. A sequência principal é ABCDDCBA. O piloto B foi excluído. O runner exige tomada, GPU em repouso, RAM livre ≥4 GiB e commit livre ≥6 GiB. Monitora RAM, commit e orçamento DXGI não local a cada ~25 ms, encerra com falha de alocação/device removal ou dez segundos sem progresso confirmado. As janelas são locais e somente os dados autorais são usados.

## Resultados por passagem

Tempos em microssegundos, memória em MiB. Cada braço contém 400 frames medidos por passagem. FPS é a taxa de produção e apresentação S_OK da cena autoral. A checagem integral de pixels e bytes também ocupa tempo no intervalo de apresentação.

| Série | Braço | FPS médio / mediano / 1% low | Frame P50/P95/P99 | Maior frame | Preparação P50 | GPU direta P50 | Privada / não local |
|---|---|---|---|---:|---:|---:|---|
| sequencial | A-0 | 88.89 / 89.62 / 48.98 | 11158 / 12694 / 16792 | 24959 | 804 | 3124 | 348 / 206 |
| sequencial | B-1 | 89.70 / 90.03 / 59.17 | 11108 / 12918 / 15297 | 17109 | 744 | 2878 | 261 / 137 |
| sequencial | C-2 | 132.00 / 146.37 / 54.92 | 6832 / 12147 / 16959 | 20338 | 672 | 2759 | 291 / 138 |
| sequencial | D-3 | 118.39 / 125.38 / 63.46 | 7976 / 12032 / 13897 | 18157 | 772 | 2830 | 260 / 138 |
| sequencial | D-4 | 122.26 / 137.51 / 55.11 | 7272 / 12021 / 13321 | 20435 | 691 | 2822 | 261 / 138 |
| sequencial | C-5 | 126.39 / 138.60 / 56.90 | 7215 / 11692 / 14487 | 18745 | 685 | 2849 | 261 / 138 |
| sequencial | B-6 | 105.31 / 97.21 / 63.57 | 10287 / 12673 / 14585 | 17146 | 722 | 2789 | 260 / 138 |
| sequencial | A-7 | 112.88 / 117.11 / 54.00 | 8539 / 12079 / 14626 | 28656 | 965 | 2834 | 409 / 268 |
| sobreposta | C-0 | 89.09 / 89.51 / 62.16 | 11172 / 12980 / 15335 | 17265 | 5154 | 3642 | 294 / 141 |
| sobreposta | D-1 | 88.39 / 89.81 / 59.66 | 11134 / 13859 / 16422 | 16821 | 4778 | 3603 | 264 / 141 |
| sobreposta | D-2 | 84.78 / 88.25 / 37.69 | 11331 / 15631 / 24386 | 28572 | 4643 | 3650 | 262 / 139 |
| sobreposta | C-3 | 88.43 / 89.70 / 57.03 | 11148 / 13711 / 16684 | 18178 | 5121 | 3587 | 263 / 141 |
| sobreposta | D-4 | 87.17 / 88.93 / 52.29 | 11245 / 14300 / 17712 | 20865 | 5284 | 3605 | 263 / 141 |
| sobreposta | C-5 | 84.12 / 87.54 / 38.56 | 11423 / 16590 / 23730 | 27408 | 5102 | 3606 | 263 / 141 |
| sobreposta | C-6 | 89.37 / 89.61 / 60.74 | 11159 / 12985 / 15374 | 17097 | 5661 | 3550 | 263 / 141 |
| sobreposta | D-7 | 89.49 / 89.25 / 63.25 | 11205 / 12636 / 14157 | 18493 | 5607 | 3554 | 263 / 141 |

| Série sobreposta | GPU da cópia parcial P50/P95/P99 | Espera CPU da última fence P50/P95/P99 | Fence pronta / esperas por evento / µs totais |
|---|---|---|---|
| C-0 | 4 / 10 / 11 | 4 / 9 / 11 | 0 / 412 / 1771 |
| D-1 | 3 / 6 / 6 | 0 / 0 / 0 | 412 / 0 / 0 |
| D-2 | 3 / 6 / 6 | 0 / 0 / 1 | 412 / 0 / 0 |
| C-3 | 3 / 7 / 8 | 5 / 10 / 15 | 0 / 412 / 2039 |
| D-4 | 3 / 6 / 6 | 0 / 0 / 1 | 412 / 0 / 0 |
| C-5 | 5 / 11 / 11 | 5 / 11 / 16 | 0 / 412 / 2017 |
| C-6 | 3 / 9 / 10 | 5 / 9 / 17 | 0 / 412 / 1895 |
| D-7 | 3 / 5 / 6 | 0 / 0 / 0 | 412 / 0 / 0 |


Na segunda série, os comandos da fila direta que produzem os dados rodam antes das listas de draws. A compute consome a palavra da geração atual e a COPY captura o resultado. A fila direta pode renderizar enquanto essas filas avançam. Há um destino de leitura imediata separado do destino de leitura posterior. O consumidor posterior só mapeia os bytes após confirmar a fence de COPY. Os timestamps da cópia parcial incluem sua transição. Os tempos dos comandos de filas diferentes podem se sobrepor. Quando a submissão gráfica é dividida, o intervalo das queries de início/fim da fila direta inclui a lacuna entre as submissões.

**Efeito isolado.** Em cada passagem da primeira e da segunda séries, o padrão de pedidos oferece 16 fatias contíguas seguidas por uma lacuna. O agrupamento reduziu 66.304 comandos para 4.144 (−93,75%) nos 412 frames incluindo aquecimento. O volume permaneceu em 16.973.824 bytes. Na série sobreposta, a cópia parcial teve P99 de 8–11 µs em C e 6 µs em D. Com trabalho independente suficiente, as 412 consultas de D encontraram a fence já concluída. A mediana do custo de confirmação da CPU caiu de 4–5 µs para menos da resolução de 1 µs do contador. Esse padrão de adjacência e essa taxa de acertos são propriedades da bancada.

**Efeito no frame.** Na série sequencial, o agrupamento melhorou o P99 nos dois pares, mas piorou o frame mediano nos dois. Na série sobreposta, o P99 de D piorou nos dois primeiros pares e melhorou nos dois últimos. A maior piora foi de 16,684 para 24,386 ms. As trocas de sinal também aparecem no 1% low. Entre as 16 passagens, o monitor registrou no mínimo 8.471 MiB de RAM e 16.201 MiB de commit disponíveis. A memória privada atingiu 409 MiB, o uso não local 268 MiB. A temperatura inicial da GPU variou de 43,50 a 48,38 °C e o clock inicial de 240 a 1.815 MHz. Ordem alternada não elimina diferenças de frequência, agendamento e estado de cache. As medições de custo local são mais estáveis que o P99 de apresentação.

## Limites da atribuição

No log do título, o indicador «copiando de volta» inclui o trabalho do relay e as esperas podem ocorrer em paralelo com a thread de submissão. Nem todos os pedidos são candidatos a união e o teste não estima quantos deles são contíguos no título. Também não foi identificado um contrato que permita publicar uma textura obrigatória após sinalizar sua conclusão ao convidado. A próxima medição de maior valor é correlacionar o primeiro consumidor realmente bloqueado, a fence produtora e o tempo de publicação do merge, usando a nova contagem de intervalos e comandos. O corte necessário para 30 FPS na janela histórica mediana continua em aproximadamente 52,5 ms por frame.

## Série de maior pressão e sobreposição

A última série usou 64 imagens autorais distintas de 1.920 × 1.080 RGBA8, totalizando 506,25 MiB de uploads úteis em rotação. A GPU lê a imagem escolhida como fonte de textura. A CPU atualiza metades alternadas de cada imagem e o verificador confere também a metade intacta da geração anterior. A cobertura do scissor passou de 8 × 8 para 96 × 48 pixels por draw. A área restante do frame apresentado continua participando do streaming e do readback integral. Foram 80 frames de aquecimento, cobrindo todo o conjunto de imagens, e 400 medidos por processo. Houve dependências GRAPHICS → COMPUTE → COPY e trabalho gráfico independente enquanto as outras filas avançavam.

O controle A/B foi recompilado a partir de um arquivo Git do commit completo `26ecef0acc44fd55ff915420c5a4fd4410195e60`, com a mesma fonte de teste da bancada de streaming e somente um adaptador convencional no módulo de teste. O adaptador grava cada pedido original separadamente e confirma a fence produtora. O caminho de produção da Etapa 09 é o do commit. C/D executaram o mesmo libtest candidato, com os mesmos relógios internos, queries, limites, shader e verificador.

| Série | Braço | FPS médio / mediano / 1% low | Frame P50/P95/P99 | Maior frame | Preparação P50 | GPU direta P50 | Privada / não local |
|---|---|---|---|---:|---:|---:|---|
| streaming | A-0 | 82.72 / 87.57 / 49.80 | 11420 / 17110 / 19114 | 21905 | 4436 | 4519 | 895 / 707 |
| streaming | B-1 | 80.27 / 85.65 / 51.49 | 11676 / 17440 / 19083 | 19705 | 4423 | 4620 | 764 / 640 |
| streaming | C-2 | 78.77 / 85.81 / 52.61 | 11653 / 18001 / 18604 | 19278 | 4428 | 4626 | 793 / 641 |
| streaming | D-3 | 75.71 / 82.62 / 51.80 | 12103 / 18014 / 18808 | 19869 | 5127 | 4646 | 764 / 641 |
| streaming | D-4 | 73.64 / 80.36 / 35.03 | 12444 / 18467 / 23647 | 29845 | 4793 | 4756 | 764 / 641 |
| streaming | C-5 | 73.29 / 80.91 / 36.30 | 12360 / 18294 / 25465 | 28947 | 4692 | 4749 | 764 / 641 |
| streaming | B-6 | 76.64 / 85.16 / 50.97 | 11742 / 18205 / 19498 | 19884 | 4635 | 4638 | 764 / 641 |
| streaming | A-7 | 80.52 / 87.90 / 53.48 | 11377 / 17521 / 18547 | 18775 | 5512 | 4375 | 850 / 708 |

O uso não local permaneceu em 641 MiB nos quatro braços C/D. A memória privada teve picos de 793 e 764 MiB em C, e 764 MiB nas duas passagens D. A proteção registrou no mínimo 9.851 MiB de RAM física e 19.339 MiB de commit disponíveis nesta série. A maior memória privada entre os oito processos foi 895 MiB, no convencional. As temperaturas iniciais foram 47,84–49,41 °C. Os clocks iniciais variaram de 210 a 975 MHz. O experimento não fixa a política de energia nem a frequência do equipamento.

O agrupamento converteu 76.800 pedidos em 4.800 comandos de transferência por passagem, incluindo aquecimento. Foram exatamente 19.660.800 bytes nos dois modos. O P95 da operação parcial na GPU caiu de 10/11 para 5/5 µs. O P99 da mesma operação foi 11/34 contra 5/33 µs. No primeiro par, o P99 do **frame** piorou de 18,604 para 18,808 ms. No segundo, caiu de 25,465 para 23,647 ms. A mediana do frame piorou de 11,653 para 12,103 ms e de 12,360 para 12,444 ms. A economia local não atingiu o critério de 15% no caminho crítico. Por isso a alteração está disponível apenas por escolha explícita e não foi adicionada aos perfis.

As 24 passagens das três séries somaram 9.600 frames medidos, além dos aquecimentos. Não houve divergência de pixels nem de bytes. A bancada reutiliza endereços de upload e verifica gerações parciais, mas não reproduz o universo de aliases e a pressão de 18 GiB privados do título. O custo de ler todos os pixels para verificação também está no frame medido. A sessão interativa com a alteração ativa ainda está pendente.

## Arquivos e reprodução

| Arquivo | Alteração |
|---|---|
| `crates/victory-gpu/src/host/readback.rs` | Agrupamento contíguo, contadores e testes de ordenação, gerações e fence. |
| `crates/victory-gpu/src/host.rs` | Integração no relay e no caminho síncrono, confirmação da fence e contagem dos intervalos candidatos antes e depois da união. |
| `crates/victory-gpu/src/texback.rs` | Ciclo de vida das cópias de textura, tickets obsoletos e memória de readback retida pelas listas. |
| `crates/victory-gpu/src/host/stage08_tests.rs` | Cena parametrizada, verificadores de bytes e pixels, timestamps e dependências entre filas. |
| `scripts/build-stage10-baseline.py` e `scripts/bench-stage10.py` | Construção da bancada com o backend histórico e execução alternada com limites de segurança. |
| `docs/ROADMAP.md` e este relatório | Decisão sobre a política e evidências da Etapa 10. |

Comandos PowerShell para reproduzir a série de streaming na raiz do repositório, com o hardware e o compilador de shaders da bancada disponíveis:

```powershell
python scripts/build-stage10-baseline.py
$artifacts = cargo test --release --locked -p victory-gpu --lib --no-run --message-format=json-render-diagnostics | ForEach-Object { $_ | ConvertFrom-Json }
$fixture = ($artifacts | Where-Object { $_.target.name -eq 'victory_gpu' -and $_.executable }).executable
python scripts/bench-stage10.py target/stage10-results/stage09-streamed-tests.exe $fixture --streamed --overlap --output target/stage10-results/repro-stream
```

Os 24 registros de resultados estão em `target/stage10-results/comparativos.json`. O binário de teste do backend histórico na série de streaming tem SHA-256 `419A88691E6D05101BC7C1E59EAFE69164D4A16405F7F0D34B53DA45928795DF`; o candidato medido tem SHA-256 `93F793591F0BF368884BDEFBB88687B82227B85B659234DD69D17EBD45791836`. A instrumentação final de retenção de texback foi incluída depois dessa medição. A série exercita o gravador de readback e a espera de produção, mas não percorre o caminho de publicação de texturas do título. O contador de bytes publicados mede o footprint lógico processado por publicações concluídas. O tráfego físico no barramento e os bytes efetivamente alterados no destino exigem medidas distintas.

O executável de entrega é `target/release/victory.exe`, versão `0.1.0`, SHA-256 `68DCC560A2E5A546770CDCF1BADD8CCD2E009C503BDEA22DD51562CCA2FF860F`. A revisão indicada no build identifica o commit-base. As alterações da Etapa 10 estão no worktree da main.

## Validação do executável entregue

| Comando | Resultado local |
|---|---|
| `cargo check --workspace` | Aprovado. |
| `cargo test -p victory-gpu --lib -- --test-threads=1` | 530 aprovados, 52 ignorados. |
| `cargo test -p victory-gpu --lib --features diagnostics -- --test-threads=1` | 583 aprovados, 52 ignorados. |
| `cargo test --workspace -- --test-threads=1` | 1.203 aprovados, 65 ignorados, zero falhas. Contagem por alvo, sem duplicar subprocessos filtrados. |
| `cargo clippy -p victory-gpu --all-targets` | Aprovado. |
| `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings` | Aprovado. |
| `cargo xtask policy` | Aprovado. |
| `cargo build --release -p victory` | Compilado. O executável respondeu a `--version`. |

Os avisos do linker MSVC nas validações de release e workspace correspondem às mensagens de criação de arquivos auxiliares `.lib` e `.exp`. Os resumos individuais, incluindo os testes ignorados e suas justificativas quando disponíveis, estão em `target/stage10-results/delivery/`. A cena D3D12 que requer execução explícita foi exercitada nas 24 passagens. A cobertura de device removal verifica o tratamento do valor sentinela da fence. Não foi induzida uma remoção física do dispositivo.
