# Revela

O editor de fotos feito para o KoemaOS.

## Language

**Revela**:
O aplicativo que revela e edita fotos guardadas no computador, inclusive as RAW de câmera, sem mexer no arquivo original. O nome é o mesmo em português, inglês e espanhol (é nome próprio); o que ele é aparece na descrição do lançador.
_Avoid_: editor de imagens, photo editor (como nome do aplicativo)

**Look**:
Um tratamento de cor e tom pronto, com nome próprio e família, aplicado à foto numa intensidade que a pessoa escolhe. O Revela traz 28, todos desenhados para ele. Em inglês e espanhol, Look.
_Avoid_: filtro, perfil, estilo

**Família**:
Um grupo de looks com o mesmo caráter: Clássico, Quente, Frio, Desbotado, Cinema, Noite, Preto e branco. Cada família tem 4 looks.
_Avoid_: categoria, coleção

**Predefinição**:
Um conjunto de ajustes que a pessoa guarda com um nome para aplicar em outras fotos. Em inglês, Preset; em espanhol, Ajuste preestablecido.
_Avoid_: preset (em português), receita, look

**Ajustes**:
Tudo o que foi feito numa foto: o look e a intensidade, cada controle, a curva, o recorte. O arquivo original não muda; os ajustes ficam guardados à parte. Em inglês, Edits; em espanhol, Ajustes.
_Avoid_: receita, edição (como nome do conjunto), configurações

**Arquivo de ajustes**:
O arquivo que guarda os Ajustes de uma foto, com o nome da foto e a extensão `.revela`, numa pasta oculta `.revela` dentro da pasta da foto; quando a pasta não aceita escrita, fica na pasta de dados do Revela. O original nunca é alterado.
_Avoid_: sidecar, receita, projeto


**Revelação**:
O passo que transforma a foto (RAW ou não) na imagem vista, com os controles de luz, cor, curva, HSL, color grading, detalhe, grão e vinheta. O painel com esses controles é o painel de revelação.
_Avoid_: develop (em português), processamento (na tela)

**Auto**:
O ajuste de luz e cor que o Revela calcula da própria foto, sem rede. Fica nos Ajustes como qualquer outro e pode ser mudado depois.
_Avoid_: mágica, correção automática

**Prévia embutida**:
A imagem JPEG que a câmera grava dentro do arquivo RAW. O Revela a mostra só para ver quando não consegue revelar aquele RAW.
_Avoid_: miniatura (é outra coisa), thumbnail

**Biblioteca**:
A vista do Revela que mostra as fotos das pastas escolhidas em grade, para ver, marcar e escolher quais revelar. Lê as pastas como estão; não importa nem copia fotos.
_Avoid_: catálogo, galeria, coleção

**Miniatura**:
A imagem pequena de uma foto na grade da Biblioteca ou na faixa de Revelar.
_Avoid_: thumbnail, prévia embutida (é outra coisa)

**Faixa**:
A fileira de miniaturas embaixo da foto em Revelar: as fotos da mesma sequência (a da Biblioteca, quando a foto veio de lá; senão as da pasta dela), com a foto aberta marcada.
_Avoid_: tira

**Estrelas**:
A nota de 0 a 5 que a pessoa dá a uma foto.
_Avoid_: nota, avaliação, rating

**Escolhida / Rejeitada**:
A marca de escolha de uma foto: Escolhida, Rejeitada ou sem marca. Rejeitar só marca; o Revela nunca apaga uma foto.
_Avoid_: favorita, descartada, pick, reject (em português)

**Etiqueta de cor**:
Uma cor (vermelho, amarelo, verde, azul ou roxo) que a pessoa põe numa foto para agrupar como quiser.
_Avoid_: tag, rótulo

**Modo Simples**:
A outra roupa de Revelar: a foto ocupa quase a janela e embaixo ficam as famílias, os 4 looks da família aberta com a Intensidade, o Auto e quatro barras (Luz, Contraste, Cor e Saturação). Os Ajustes, o histórico e a foto são os mesmos do modo Pro; trocar de modo não perde nada. O Revela lembra o último; a primeira vez abre no Pro. Em inglês, Simple mode; em espanhol, Modo Simple.
_Avoid_: modo básico, modo fácil

**Modo Pro**:
Revelar com todos os controles: a coluna dos looks, o painel com as seções, a curva e o recorte. Em inglês, Pro mode; em espanhol, Modo Pro.
_Avoid_: modo avançado, modo completo

**Cull**:
O modo de escolha: uma foto grande por vez, e cada marca avança para a próxima.
_Avoid_: triagem, seleção

**Compare**:
Duas fotos lado a lado, com zoom e arraste juntos, para escolher a melhor.
_Avoid_: comparar (como nome do modo)

**Survey**:
As fotos selecionadas todas juntas num mosaico, para ver a série de uma vez.
_Avoid_: mosaico (como nome do modo), visão geral

**Aviso de clipping**:
A tecla J pinta a foto na tela: vermelho onde um canal chegou ao branco, azul onde todos chegaram ao preto. Não muda os Ajustes nem a exportação. Os dois triângulos do histograma ligam cada lado e acendem quando a foto tem pixels naquele extremo.
_Avoid_: estouro, zebra

**Forma de onda**:
O quadro do histograma trocado, pela tecla W, por um gráfico da foto coluna a coluna, da esquerda para a direita: Luz (a luminância) ou RGB (os três canais lado a lado).
_Avoid_: waveform (em português), osciloscópio

**Prova de papel**:
A foto na tela mostrada como o perfil ICC do papel e da impressora a imprimiria, pelo item do menu ☰ (a janela escolhe o perfil, o encaixe e as opções; o interruptor liga e desliga). Vale só para a vista da foto, não entra nos Ajustes nem nas miniaturas, no histograma e na forma de onda, e a barra de baixo diz o nome do perfil enquanto está ligada.
_Avoid_: soft proof, simulação de impressão

**Perfil de cor**:
O arquivo `.icc` ou `.icm` de uma impressora, de um papel ou de uma tela, escolhido pela pessoa (o Revela não traz perfis). Serve à Prova de papel e à exportação, que grava a foto nesse perfil em vez do sRGB (RGB em JPEG, PNG e TIFF; CMYK só em TIFF).
_Avoid_: perfil ICC (na interface), paleta de cores

**Simular o papel e a tinta**:
Opção da Prova de papel: o branco e o preto da foto passam a ser os do papel e da tinta (colorimetria absoluta), em vez de ficarem brancos e pretos.
_Avoid_: papel realista

**Fora do papel**:
Cor da foto que o papel e a tinta do perfil não conseguem imprimir. A opção "Mostrar as cores fora do papel" as pinta de cinza médio na tela; a exportação nunca as pinta.
_Avoid_: fora de gama, gamut

**Paleta de comandos**:
A caixa de busca do Ctrl K, no alto da janela: acha ações, vistas, looks, predefinições e seções ou controles do painel, sem acento e por pedaço de palavra, com o atalho de cada um à vista.
_Avoid_: menu de comandos, barra de busca

**Lente**:
A seção do painel com a correção do que a lente faz na foto: a correção que a própria câmera grava no RAW (um interruptor que só vale para o arquivo que a traz, e que revela a foto de novo), a Distorção, a Vinheta da lente e as Franjas. Em inglês, Lens; em espanhol, Lente.
_Avoid_: correção de lente (como nome da seção), banco de lentes (o Revela não tem)

**Distorção**:
O quanto a lente curva as linhas retas: de -100 (corrige o barril, em que as bordas estufam) a 100 (corrige a almofada, em que se afundam). Em inglês, Distortion; em espanhol, Distorsión.
_Avoid_: aberração (é outra coisa)

**Vinheta da lente**:
O escurecimento dos cantos que a própria lente faz, que a Quantidade clareia ou escurece e o Ponto médio decide onde começa. Fica centrada no meio da foto antes do recorte, ao contrário da Vinheta dos Efeitos, que segue o recorte. Em inglês, Lens vignette; em espanhol, Viñeta de la lente.
_Avoid_: vinheta (sozinha: é a dos Efeitos)

**Franjas**:
A cor falsa, roxa ou verde, que aparece nas bordas de alto contraste. Roxo e Verde tiram cada uma, só junto das bordas, e o Automático escolhe quanto medindo as bordas da foto. Em inglês, Fringes; em espanhol, Franjas.
_Avoid_: aberração cromática (é a causa, não o que se vê), halo

**Perspectiva**:
No Recortar, as barras Vertical, Horizontal, Escala e Proporção, que deformam a foto como uma câmera deslocada faria, e o Auto e a Guiada, que as acham sozinhos. Guarda-se junto com o recorte. Em inglês, Perspective; em espanhol, Perspectiva.
_Avoid_: keystone, correção de linhas

**Guiada**:
A perspectiva por linhas desenhadas pela pessoa: até 4 linhas sobre a foto, que ela move pelas pontas ou apaga com Delete; as mais em pé viram verticais e as mais deitadas viram horizontais, e o Revela acha o giro e a perspectiva que as endireitam. Em inglês, Guided; em espanhol, Guiada.
_Avoid_: manual

**Máscara**:
Uma área da foto com ajustes só dela: uma forma (Gradiente linear, Radial, Pincel ou Céu, que o programa encontra na foto), as faixas que a afinam e os ajustes de Luz, Cor, Claridade, Textura, Neblina, Nitidez e Ruído, somados aos da foto onde a máscara pesa. A lista fica na seção Máscaras, no alto do Revelar; até 16 por foto. A posição é guardada em partes da foto em pé, não da tela. Em inglês, Mask; em espanhol, Máscara.
_Avoid_: camada, seleção

**Gradiente linear**:
A máscara que pesa cheio no começo e nada no fim, com a faixa entre as duas linhas como transição; arrasta-se pelas pontas. Em inglês, Linear gradient; em espanhol, Degradado lineal.
_Avoid_: degradê

**Radial**:
A máscara em elipse: o centro, dois raios e o giro (a ponta do primeiro raio os muda juntos), com a Suavidade da borda e o Inverter. Em inglês, Radial; em espanhol, Radial.
_Avoid_: círculo, oval

**Pincel**:
A máscara pintada à mão: cada traço guarda os seus pontos com o Tamanho, a Suavidade e o Fluxo de quando foi feito, e a Borracha (ou Alt) tira o que foi pintado. Em inglês, Brush; em espanhol, Pincel.
_Avoid_: spray, caneta

**Faixa de luminância**:
O que estreita uma máscara a um trecho da luz da foto: de onde até onde, com a Suavidade da queda fora dele. Mede a luz da foto com a exposição dela, não a do ajuste da máscara. Em inglês, Luminance range; em espanhol, Rango de luminancia.
_Avoid_: máscara de luminosidade

**Faixa de cor**:
O que estreita uma máscara a uma cor da foto, escolhida com o conta-gotas, e ao que se parece com ela, na medida da Tolerância. Em inglês, Colour range; em espanhol, Rango de color.
_Avoid_: seletor de cor

**Corretivo**:
A ferramenta que cobre um defeito (uma mancha, um fio de cabelo, um ponto de poeira) com a textura de outro lugar da foto: um clique faz uma correção redonda, um arrasto faz uma com a forma do traço. Cada correção guarda o seu lugar, a sua Origem, o modo, o Tamanho, a Suavidade e a Opacidade, em partes da foto em pé, e por isso acompanha recorte, giro, espelho, perspectiva e distorção. Vale sobre a foto da fonte, antes de qualquer ajuste. Em inglês, Healing; em espanhol, Corrector.
_Avoid_: carimbo, remover objeto (outra coisa: preencher inventando o fundo)

**Corrigir**:
O modo do Corretivo em que a textura da Origem chega com o tom e a luz da borda do lugar corrigido (uma clonagem seguida de uma correção pela diferença das bordas, na linha do preenchimento de Poisson). Em inglês, Heal; em espanhol, Corregir.

**Clonar**:
O modo do Corretivo que copia a Origem fielmente, sem acertar o tom. Em inglês, Clone; em espanhol, Clonar.

**Origem**:
O lugar da foto de onde uma correção copia. O Revela o escolhe sozinho perto do defeito, numa área cuja borda se parece com a dele, e a pessoa pode arrastá-lo para outro lugar. Em inglês, Source; em espanhol, Origen.
_Avoid_: fonte (é a foto de onde tudo vem), amostra

## Termos nos três idiomas

| pt-BR | en | es |
|---|---|---|
| Revela | Revela | Revela |
| Look | Look | Look |
| Família | Family | Familia |
| Clássico | Classic | Clásico |
| Quente | Warm | Cálido |
| Frio | Cool | Frío |
| Desbotado | Faded | Desvaído |
| Cinema | Cinematic | Cine |
| Noite | Night | Noche |
| Preto e branco | Black and white | Blanco y negro |
| Intensidade | Amount | Intensidad |
| Predefinição | Preset | Ajuste preestablecido |
| Ajustes | Edits | Ajustes |
| Arquivo de ajustes | Edits file | Archivo de ajustes |
| Revelação | Develop | Revelado |
| Auto | Auto | Auto |
| Prévia embutida | Embedded preview | Vista previa incrustada |
| Exposição | Exposure | Exposición |
| Contraste | Contrast | Contraste |
| Altas luzes | Highlights | Altas luces |
| Sombras | Shadows | Sombras |
| Brancos | Whites | Blancos |
| Pretos | Blacks | Negros |
| Temperatura | Temperature | Temperatura |
| Matiz (do branco) | Tint | Matiz |
| Matiz (da cor, no HSL) | Hue | Tono |
| Vibração | Vibrance | Intensidad de color |
| Saturação | Saturation | Saturación |
| Curva | Curve | Curva |
| Nitidez | Sharpening | Enfoque |
| Redução de ruído | Noise reduction | Reducción de ruido |
| Textura | Texture | Textura |
| Claridade | Clarity | Claridad |
| Neblina | Dehaze | Neblina |
| Grão | Grain | Grano |
| Vinheta | Vignette | Viñeta |
| Recortar | Crop | Recortar |
| Endireitar | Straighten | Enderezar |
| Lente | Lens | Lente |
| Distorção | Distortion | Distorsión |
| Vinheta da lente | Lens vignette | Viñeta de la lente |
| Franjas | Fringes | Franjas |
| Máscara | Mask | Máscara |
| Gradiente linear | Linear gradient | Degradado lineal |
| Radial | Radial | Radial |
| Pincel | Brush | Pincel |
| Faixa de luminância | Luminance range | Rango de luminancia |
| Faixa de cor | Colour range | Rango de color |
| Corretivo | Healing | Corrector |
| Corrigir | Heal | Corregir |
| Clonar | Clone | Clonar |
| Origem | Source | Origen |
| Perspectiva | Perspective | Perspectiva |
| Guiada | Guided | Guiada |
| Antes e depois | Before and after | Antes y después |
| Exportar | Export | Exportar |
| Desfazer / Refazer | Undo / Redo | Deshacer / Rehacer |
| Luz | Light | Luz |
| Cor | Color | Color |
| Histograma | Histogram | Histograma |
| HSL | HSL | HSL |
| Luminância | Luminance | Luminancia |
| Meios-tons | Midtones | Medios tonos |
| Color grading | Color grading | Color grading |
| Raio | Radius | Radio |
| Efeitos | Effects | Efectos |
| Proporção | Aspect ratio | Proporción |
| Espelhar | Mirror | Espejo |
| Biblioteca | Library | Biblioteca |
| Miniatura | Thumbnail | Miniatura |
| Faixa | Strip | Tira |
| Modo Simples | Simple mode | Modo Simple |
| Modo Pro | Pro mode | Modo Pro |
| Estrelas | Stars | Estrellas |
| Escolhida / Rejeitada | Picked / Rejected | Elegida / Rechazada |
| Escolher / Rejeitar | Pick / Reject | Elegir / Rechazar |
| Etiqueta de cor | Color label | Etiqueta de color |
| Cull | Cull | Cull |
| Compare | Compare | Compare |
| Survey | Survey | Survey |
| Aviso de clipping | Clipping warning | Aviso de recorte |
| Forma de onda | Waveform | Forma de onda |
| Prova de papel | Paper proof | Prueba de papel |
| Perfil de cor | Colour profile | Perfil de color |
| Simular o papel e a tinta | Simulate the paper and the ink | Simular el papel y la tinta |
| Fora do papel | Beyond the paper | Fuera del papel |
| Paleta de comandos | Command palette | Paleta de comandos |

Os nomes próprios dos 28 looks entram aqui quando cada família for aprovada pelo dono.

| Família | Look (pt-BR) | en | es |
|---|---|---|---|
| Clássico | Natural | Natural | Natural |
| Clássico | Retrato | Portrait | Retrato |
| Clássico | Vivo | Vivid | Vivo |
| Clássico | Papel | Paper | Papel |
| Quente | Mel | Honey | Miel |
| Quente | Verão | Summer | Verano |
| Quente | Barro | Clay | Barro |
| Quente | Feira | Market | Feria |
| Frio | Inverno | Winter | Invierno |
| Frio | Mata | Woods | Bosque |
| Frio | Bruma | Mist | Bruma |
| Frio | Geada | Frost | Escarcha |
| Desbotado | Algodão | Cotton | Algodón |
| Desbotado | Poeira | Dust | Polvo |
| Desbotado | Fita velha | Old tape | Cinta vieja |
| Desbotado | Álbum | Album | Álbum |
| Cinema | Estreia | Premiere | Estreno |
| Cinema | Tensão | Tension | Tensión |
| Cinema | Época | Period | Época |
| Cinema | Aço | Steel | Acero |
| Noite | Madrugada | Small hours | Madrugada |
| Noite | Letreiro | Neon sign | Letrero |
| Noite | Rua | Street | Calle |
| Noite | Esmeralda | Emerald | Esmeralda |
| Preto e branco | Grafite | Graphite | Grafito |
| Preto e branco | Carvão | Charcoal | Carbón |
| Preto e branco | Céu escuro | Dark sky | Cielo oscuro |
| Preto e branco | Âmbar | Amber | Ámbar |
