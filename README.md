# Revela

Editor de fotos para arquivos RAW de câmera e para os formatos comuns de imagem. É o editor de fotos padrão do KoemaOS e roda em qualquer distribuição Linux com GTK 4 e Vulkan. O arquivo original nunca muda: os ajustes ficam guardados numa pasta oculta `.revela`, dentro da pasta da foto.

[English below](#english)

![O Revela no tema escuro, no modo Pro, com o look Mata](data/capturas/revela-escuro.png)

![O Revela no tema claro, no modo Pro, com o look Mel](data/capturas/revela-claro.png)

![A Biblioteca, com as fotos de uma pasta em grade, com estrelas e etiquetas de cor](data/capturas/revela-biblioteca.png)

![A máscara Céu, encontrada automaticamente e mostrada em vermelho sobre a foto](data/capturas/revela-mascaras.png)

![O modo Simples, com as famílias de looks e os quatro controles de luz e cor](data/capturas/revela-simples.png)

![Recortar, com os controles de endireitar e de perspectiva](data/capturas/revela-recortar.png)

![Comparar: duas fotos lado a lado](data/capturas/revela-comparar.png)

![A janela Exportar, com formato, qualidade, tamanho e perfil de cor](data/capturas/revela-exportar.png)

## O que ele faz

- **Abre** RAW das câmeras mais comuns (DNG, CR2, CR3, NEF, ARW, RAF, ORF, RW2 e outros) e também JPEG, PNG, TIFF, WebP e HEIC.
- **Revela** com Luz, Cor, Curva, HSL, Color grading, Detalhe e Efeitos (vinheta e grão), na placa de vídeo.
- **28 looks** em sete famílias (Clássico, Quente, Frio, Desbotado, Cinema, Noite e Preto e branco), cada um com a sua Intensidade.
- **Auto**, que ajusta a luz e a cor pela própria foto.
- **Dois modos**: o Pro, com todos os controles, e o Simples, com a foto grande, os looks por família e quatro barras (Luz, Contraste, Cor e Saturação). Trocar de modo não perde nada, e o Revela lembra o último.
- **Recorte e endireitar**, antes e depois, vista dividida, histograma, desfazer e refazer.
- **Lente e perspectiva**: a correção que a câmera grava no RAW (distorção, franjas e vinheta), a Distorção, a Vinheta da lente e as Franjas na seção Lente; no Recortar, a perspectiva (Vertical, Horizontal, Escala e Proporção) com Auto (Nível, Vertical e Completo) e Guiada, que endireita por linhas que você desenha. Tudo numa só conta, sem perder qualidade.
- **Máscaras**: Gradiente linear, Radial e Pincel (com Borracha, Suavidade e Fluxo), cada uma com a Faixa de luminância e a Faixa de cor (um conta-gotas na foto) para afinar onde vale, e com os seus ajustes de Luz, Cor, Claridade, Textura, Neblina, Nitidez e Ruído, somados aos da foto. Três se fazem sozinhas, no seu computador e sem internet: Céu, Pessoa e Assunto. O pincel retoca o que elas acharam, e elas ficam na foto delas: colar os ajustes em outra não as leva. Assunto vem desligada, porque usa muita memória da placa de vídeo, e se liga no menu da janela. Até 16 por foto, numa lista que esconde, renomeia e apaga; a escolhida aparece em vermelho enquanto se edita. As posições ficam em partes da foto em pé, então acompanham o recorte, o giro, a perspectiva e a lente, e cabem em fotos de outro tamanho. O modo Simples aplica as máscaras, mas não as mostra.
- **Prova de papel** (menu ☰): escolha o perfil ICC do papel e da impressora (RGB ou CMYK; o Revela não traz perfis), o encaixe das cores (Perceptual ou Relativa), "Simular o papel e a tinta" e "Mostrar as cores fora do papel" (em cinza médio), e a foto na tela passa a mostrar como sairia impressa. Ela vale só para a vista da foto (não para as miniaturas, o histograma e a forma de onda), não entra nos ajustes e fica guardada na janela; liga e desliga pelo interruptor do mesmo menu. Ao exportar, "Perfil de cor" grava o arquivo no perfil escolhido (RGB em JPEG, PNG e TIFF; CMYK só em TIFF).
- **Corretivo**: um clique no defeito faz uma correção redonda, um arrasto faz uma com a forma do traço; a origem se escolhe sozinha perto dali (a área cuja borda mais se parece com a do defeito) e pode ser arrastada. Dois modos, Corrigir (a textura da origem com o tom e a luz da borda) e Clonar (cópia fiel), com Tamanho, Suavidade e Opacidade em cada correção, até 200 por foto, guardadas no arquivo de ajustes e valendo sobre a foto antes de qualquer outro ajuste. Acompanham recorte, giro, espelho, perspectiva e distorção.
- **Exporta** em JPEG, PNG ou TIFF (8 ou 16 bits). JPEG e PNG levam os dados da câmera; a localização (GPS) sai da foto, a menos que você peça para manter.
- **Exporta várias fotos de uma vez**: selecione-as na Biblioteca e aperte Ctrl E; elas saem numa pasta, em segundo plano, com barra de progresso e Cancelar, e nenhuma foto é sobrescrita.
- **Segue o tema** claro ou escuro do sistema: no KoemaOS, o tema e as opções de acessibilidade do Koema; nas outras distribuições, a preferência clara ou escura da área de trabalho. Em volta da foto fica sempre um cinza neutro, para a moldura não enganar o olho na cor.
- **Fala** português, inglês e espanhol.

Os termos estão em [`GLOSSARY.md`](GLOSSARY.md) e as decisões de projeto em [`docs/adr/`](docs/adr/).

## Atalhos

| Tecla | O que faz |
|---|---|
| Ctrl O | Abrir uma foto |
| Ctrl E | Exportar |
| Ctrl Z / Ctrl Shift Z | Desfazer / refazer |
| Ctrl Shift C | Copiar os ajustes da foto aberta (a lista das seções pergunta o que levar) |
| Ctrl Shift V | Colar os ajustes copiados na foto aberta (Ctrl Z desfaz) |
| A | Auto |
| R | Recortar e endireitar (Enter aplica, Esc cancela) |
| M | Abrir ou fechar as máscaras (a seção no alto do Revelar, com as alças sobre a foto) |
| O | Mostrar ou esconder o vermelho sobre a máscara escolhida |
| Q | Abrir ou fechar o Corretivo (a seção ao lado das máscaras; no Simples, passa para o Pro) |
| [ ] , . | No pincel das máscaras e no Corretivo: diminuem (`[` ou `,`) e aumentam (`]` ou `.`) o Tamanho; vale a tecla pelo que ela escreve, em qualquer teclado |
| Delete | Com a lista de máscaras em foco, apaga a máscara escolhida; com o Corretivo aberto, apaga a correção escolhida |
| Espaço | Antes e depois (segurar mostra o original só enquanto segura) |
| Y | Vista dividida, antes e depois |
| Z | Ampliar ou caber na janela |
| L | Ir aos looks (← → ↑ ↓ passam de um look a outro) |
| H | Mostrar ou esconder o histograma |
| J | Aviso de clipping: vermelho onde um canal chegou ao branco, azul onde tudo chegou ao preto (só na tela; os dois triângulos do histograma ligam cada lado) |
| W | Trocar o histograma pela forma de onda (Luz ou RGB) e de volta; o Revela lembra |
| Ctrl K | A paleta de comandos: busca ações, vistas, looks, predefinições e controles do painel (Enter executa, ↑ ↓ andam, Esc fecha) |
| G | Voltar à Biblioteca (a grade das fotos das pastas) |
| ← → | A foto vizinha da faixa de miniaturas (um controle com o foco fica com as setas dele) |
| 1 a 5, 0, P, X, U, 6 a 9 | Marcar a foto aberta, como na Biblioteca, sem passar para a próxima |
| T | Mostrar ou esconder a faixa de miniaturas (o Revela lembra) |
| C | O Cull sobre as fotos da faixa |
| Shift C | O Compare sobre as fotos da faixa, a aberta à esquerda |

Na Biblioteca (os atalhos da Revelar não valem ali):

| Tecla | O que faz |
|---|---|
| Duplo clique, Enter | Abrir a foto em Revelar |
| 1 a 5, 0 | Dar estrelas, tirar as estrelas |
| P, X, U | Escolher, rejeitar, tirar a marca |
| 6, 7, 8, 9 | Etiqueta vermelha, amarela, verde, azul (a roxa fica no menu da foto, botão direito) |
| Ctrl A | Selecionar todas |
| Ctrl Shift C | Copiar os ajustes da foto selecionada (uma só) |
| Ctrl Shift V | Colar nas fotos selecionadas; um aviso diz quantas e traz o botão Desfazer |
| C | O Cull: as fotos selecionadas, uma por vez, grandes (com uma só ou nenhuma selecionada, todas as da grade, a partir dela) |
| Shift C | O Compare: duas fotos lado a lado, a escolhida e a candidata (com uma só ou nenhuma selecionada, as da grade, a partir dela) |
| N | O Survey: as fotos selecionadas (duas ou mais) juntas num mosaico |

Predefinições: o menu ☰ tem "Guardar como predefinição…", que pede um nome e as seções a levar. Elas aparecem em "Minhas predefinições", no fim da coluna dos looks; um clique aplica só as seções guardadas (Ctrl Z desfaz), e o botão direito na miniatura renomeia ou apaga. Cada predefinição é um arquivo em `~/.local/share/revela/predefinicoes/`, que se pode copiar a outro computador.

No Cull, cada tecla de marcar grava e passa para a próxima foto (na última, grava e fica); ← → andam sem marcar; Esc ou C voltam. A foto rejeitada continua na sequência.

No Compare, a escolhida fica à esquerda e a candidata à direita; ← → trocam a candidata (pulando a escolhida), S troca as duas de lado; Z (ajustar, 100%) e a roda ampliam, e o arraste move as duas fotos juntas, no mesmo ponto e com o mesmo campo de visão. Clique num lado para dar o foco a ele: P, X, U, 0 a 5 e 6 a 9 marcam a foto com o foco, sem passar adiante. Esc ou Shift C voltam, com a escolhida selecionada.

No Survey, o clique ou ← → ↑ ↓ andam o foco, e as teclas de marcar valem para a foto com o foco. Delete ou Backspace tiram a foto do mosaico sem apagar nada do disco. Esc ou N voltam, com as fotos que ficaram selecionadas.

As teclas valem para todas as fotos selecionadas (Ctrl ou Shift com o clique). O Revela guarda as marcas no arquivo de ajustes de cada foto, na pasta oculta `.revela`, e nunca apaga uma foto.

Dê um duplo clique numa barra para ela voltar ao padrão.

## Instalar

- **KoemaOS:** o Revela já vem instalado (pacote `koema-revela`).
- **Arch Linux e derivadas:** a receita do pacote está em [`pacote/arch/`](pacote/arch/PKGBUILD). Ela compila uma versão publicada do Revela:

  ```
  cd pacote/arch
  makepkg -si
  ```

- **Outras distribuições:** baixe o AppImage ou o Flatpak na [página de versões](../../releases). Os dois precisam de um driver Vulkan: com placa de vídeo, o Revela é rápido; sem ela, ele usa o processador, fica mais lento e a máscara Assunto não funciona.
  - **AppImage:** confira a soma (`sha256sum -c Revela-<versão>-x86_64.AppImage.sha256`), dê permissão de execução (`chmod +x Revela-<versão>-x86_64.AppImage`) e abra. Ele pede a biblioteca C 2.39 ou mais nova (Ubuntu 24.04, Debian 13, Fedora 40 ou mais novos).
  - **Flatpak:** `flatpak install --user Revela-<versão>-x86_64.flatpak`. O Flatpak busca no Flathub o GNOME 51, sobre o qual ele roda.
- **Montar os pacotes:** o AppImage com `scripts/appimage.sh` (que no fim lê nele, com `scripts/names.py`, os nomes que um leitor de tela ouve nos menus: se falhar, não publique) e o Flatpak com a receita `flatpak/org.koema.Revela.yml`.
  - **O que a leitura precisa:** `kwin_wayland`, `dbus-daemon`, `at-spi2-core`, `python-gobject`, `libei` e as localidades `pt_BR.UTF-8` e `en_US.UTF-8`. `scripts/names.py --needs` diz o que falta, e o `scripts/appimage.sh` pergunta isso antes de começar.
  - **Quem roda o `scripts/appimage/montar.sh` direto pula a leitura:** rode `scripts/names.py <AppImage>` antes de publicar. O Flatpak não é lido.

## Compilar e testar

É preciso: Rust 1.93 ou mais novo; GTK 4.22 ou mais novo; libheif 1.17 ou mais novo; um driver Vulkan para a placa de vídeo; gettext; `pkg-config`.

```
cargo build --locked
cargo test --locked
```

Os testes que usam a placa de vídeo falham quando não há uma. Numa máquina sem placa, `REVELA_TESTS_WITHOUT_CARD=1 cargo test --locked` os pula, e cada um diz isso.

Os testes da máscara Assunto falham quando falta o arquivo da rede dela, `data/masks/subject/subject.bin`, grande demais para o repositório; o `LICENSE` da pasta diz como fazê-lo. `REVELA_TESTS_WITHOUT_SUBJECT=1` pula esses testes, e cada um diz isso.

Os fluxos da janela são testes ignorados pelo `cargo test`; `scripts/flows.sh` roda todos, cada um numa tela privada e com uma pasta pessoal de mentira (pede `gtk4-broadwayd`), e diz quais passaram. Rode-o antes de dar uma mudança por pronta. O que alguns fluxos pedem a mais está no começo do roteiro.

## Licença

GPL-3.0 ou posterior. O texto está em [`LICENSE`](LICENSE).

Os arquivos RAW são lidos pelo FlashRaw (MIT ou Apache-2.0), uma dependência baixada pelo Cargo.

As fotos das capturas vieram do Wikimedia Commons: em CC0, de Romain Guy, Johannes Plenio e Jebulon; em domínio público, de Tony Grist, George Chernilevsky, Reggaeman, Alpsdake, Gorgo, Ciar, Adrian Pingstone, Abasaa e Komencanto, modificada por ArtMechanic.

---

<details id="english">
<summary><strong>English</strong></summary>

## Revela

A photo editor for camera RAW files and the common image formats. It is the default photo editor of KoemaOS and runs on any Linux distribution with GTK 4 and Vulkan. The original file never changes: the edits are kept in a hidden `.revela` folder, inside the photo's folder.

![Revela in the dark theme, in Pro mode, with the Woods look](data/capturas/revela-escuro.png)

![Revela in the light theme, in Pro mode, with the Honey look](data/capturas/revela-claro.png)

![The Library, with the photos of a folder in a grid, with stars and colour labels](data/capturas/revela-biblioteca.png)

![The Sky mask, found automatically and shown in red over the photo](data/capturas/revela-mascaras.png)

![Simple mode, with the look families and the four light and colour controls](data/capturas/revela-simples.png)

![Crop, with the straighten and perspective controls](data/capturas/revela-recortar.png)

![Compare: two photos side by side](data/capturas/revela-comparar.png)

![The Export window, with format, quality, size and colour profile](data/capturas/revela-exportar.png)

### What it does

- **Opens** RAW files from the most common cameras (DNG, CR2, CR3, NEF, ARW, RAF, ORF, RW2 and others), and also JPEG, PNG, TIFF, WebP and HEIC.
- **Develops** with Light, Colour, Curve, HSL, Colour grading, Detail and Effects (vignette and grain), on the graphics card.
- **28 looks** in seven families (Classic, Warm, Cool, Faded, Cinema, Night and Black and white), each with its own Intensity.
- **Auto**, which sets the light and colour from the photo itself.
- **Two modes**: Pro, with every control, and Simple, with the big photo, the looks by family and four bars (Light, Contrast, Colour and Saturation). Switching modes loses nothing, and Revela remembers the last one.
- **Crop and straighten**, before and after, split view, histogram, undo and redo.
- **Lens and perspective**: the correction the camera writes into a RAW (distortion, fringes and vignetting), plus Distortion, Lens vignette and Fringes in the Lens section; in the Crop tool, the perspective (Vertical, Horizontal, Scale and Aspect) with Auto (Level, Vertical and Full) and Guided, which straightens by lines you draw. All of it in one transformation, with one resampling.
- **Masks**: Linear gradient, Radial and Brush (with Eraser, Softness and Flow), each refined by a Luminance range and a Colour range (a picker on the photo) to say where it holds, and each with its own Light, Colour, Clarity, Texture, Dehaze, Sharpening and Noise adjustments, added to the photo's. Three make themselves, on your computer and with no internet: Sky, Person and Subject. The brush touches up what they found, and they stay with their photo: pasting the edits on another does not take them along. Subject comes turned off, because it uses a lot of the graphics card's memory, and is turned on in the window's menu. Up to 16 per photo, in a list that hides, renames and deletes; the chosen one shows in red while it is edited. Positions are kept as parts of the upright photo, so they follow the crop, the turns, the perspective and the lens, and fit a photo of another size. Simple mode applies the masks but does not show them.
- **Paper proof** (the ☰ menu): choose the ICC profile of the paper and the printer (RGB or CMYK; Revela brings none), how the colours are fitted (Perceptual or Relative), "Simulate the paper and the ink" and "Show the colours beyond the paper" (in middle grey), and the photo on the screen shows how it would print. It only touches the photo's own view (not the thumbnails, the histogram or the waveform), is not part of the edits and is kept by the window; the switch in the same menu turns it on and off. When exporting, "Colour profile" writes the file in the chosen profile (RGB in JPEG, PNG and TIFF; CMYK in TIFF only).
- **Healing**: a click on a blemish makes a round correction, a drag one the shape of the stroke; the source picks itself nearby (the area whose edge looks most like the blemish's) and can be dragged. Two modes, Heal (the source's texture with the tone and light of the edge) and Clone (a faithful copy), with Size, Softness and Opacity on each correction, up to 200 per photo, kept in the edits file and applied to the photo before any other adjustment. They follow the crop, turns, mirror, perspective and distortion.
- **Exports** to JPEG, PNG or TIFF (8 or 16 bits). JPEG and PNG carry the camera data; the location (GPS) is left out unless you ask to keep it.
- **Exports many photos at once**: select them in the Library and press Ctrl E; they go to a folder in the background, with a progress bar and Cancel, and no photo is overwritten.
- **Follows** the light or dark theme of the system: on KoemaOS, Koema's theme and accessibility options; on other distributions, the desktop's light or dark preference. Around the photo there is always a neutral grey, so the frame does not fool the eye about colour.
- **Speaks** Portuguese, English and Spanish.

The terms are in [`GLOSSARY.md`](GLOSSARY.md) and the design decisions in [`docs/adr/`](docs/adr/) (in Portuguese).

### Shortcuts

| Key | What it does |
|---|---|
| Ctrl O | Open a photo |
| Ctrl E | Export |
| Ctrl Z / Ctrl Shift Z | Undo / redo |
| Ctrl Shift C | Copy the open photo's edits (the list of sections asks what to take) |
| Ctrl Shift V | Paste the copied edits onto the open photo (Ctrl Z undoes) |
| A | Auto |
| R | Crop and straighten (Enter applies, Esc cancels) |
| M | Open or close the masks (the section at the top of Develop, with the handles over the photo) |
| O | Show or hide the red over the chosen mask |
| Q | Open or close Healing (the section beside the masks; in Simple it goes to Pro) |
| [ ] , . | On the masks' brush and in Healing: make the Size smaller (`[` or `,`) and larger (`]` or `.`); a key counts by what it types, on any keyboard |
| Delete | With the list of masks focused, deletes the chosen mask; with Healing open, deletes the chosen correction |
| Space | Before and after (holding it shows the original only while held) |
| Y | Split view, before and after |
| Z | Zoom in or fit the window |
| L | Go to the looks (← → ↑ ↓ move from one look to another) |
| H | Show or hide the histogram |
| J | Clipping warning: red where a channel reached white, blue where everything reached black (on screen only; the two triangles of the histogram switch each side) |
| W | Swap the histogram for the waveform (Light or RGB) and back; Revela remembers |
| Ctrl K | The command palette: searches actions, views, looks, presets and the panel's controls (Enter runs, ↑ ↓ move, Esc closes) |
| G | Back to the Library (the grid of the photos in the folders) |
| ← → | The neighbouring photo in the thumbnail strip (a focused control keeps its own arrows) |
| 1 to 5, 0, P, X, U, 6 to 9 | Mark the open photo, as in the Library, without moving on |
| T | Show or hide the thumbnail strip (Revela remembers) |
| C | The Cull over the strip's photos |
| Shift C | The Compare over the strip's photos, the open one on the left |

In the Library (the Develop shortcuts do not apply there):

| Key | What it does |
|---|---|
| Double-click, Enter | Open the photo in Develop |
| 1 to 5, 0 | Give stars, clear the stars |
| P, X, U | Pick, reject, clear the mark |
| 6, 7, 8, 9 | Red, yellow, green, blue label (purple is in the photo's menu, right button) |
| Ctrl A | Select all |
| Ctrl Shift C | Copy the edits of the selected photo (one only) |
| Ctrl Shift V | Paste onto the selected photos; a notice says how many and has an Undo button |
| C | The Cull: the selected photos, one at a time, large (with one or none selected, all the grid's, starting from it) |
| Shift C | The Compare: two photos side by side, the chosen and the candidate (with one or none selected, the grid's, starting from it) |
| N | The Survey: the selected photos (two or more) together in a mosaic |

Presets: the ☰ menu has "Guardar como predefinição…" (Save as preset…), which asks for a name and the sections to carry. They show under "Minhas predefinições" (My presets) at the end of the looks column; a click applies only the saved sections (Ctrl Z undoes), and a right click on the thumbnail renames or deletes. Each preset is one file in `~/.local/share/revela/predefinicoes/`, which can be copied to another computer.

In the Cull each marking key writes the mark and moves on to the next photo (on the last one it writes and stays); ← → walk without marking; Esc or C go back. A rejected photo stays in the sequence.

In the Compare the chosen photo is on the left and the candidate on the right; ← → change the candidate (skipping the chosen one), S swaps the two sides; Z (fit, 100%) and the wheel zoom, and a drag moves both photos together, at the same point and the same field of view. Click a side to give it the focus: P, X, U, 0 to 5 and 6 to 9 mark the photo with the focus, without moving on. Esc or Shift C go back, with the chosen photo selected.

In the Survey a click or ← → ↑ ↓ move the focus, and the marking keys apply to the photo with the focus. Delete or Backspace take the photo out of the mosaic without deleting anything from the disk. Esc or N go back, with the photos that stayed selected.

The keys apply to every selected photo (Ctrl or Shift with the click). Revela keeps the marks in each photo's edits file, in the hidden `.revela` folder, and never deletes a photo.

Double-click a slider to put it back to its default.

### Install

- **KoemaOS:** Revela comes installed (package `koema-revela`).
- **Arch Linux and derivatives:** the package recipe is in [`pacote/arch/`](pacote/arch/PKGBUILD). It builds a published release of Revela:

  ```
  cd pacote/arch
  makepkg -si
  ```

- **Other distributions:** download the AppImage or the Flatpak from the [releases page](../../releases). Both need a Vulkan driver: with a graphics card, Revela is fast; without one, it uses the processor, is slower, and the Subject mask does not work.
  - **AppImage:** check the sum (`sha256sum -c Revela-<version>-x86_64.AppImage.sha256`), make it executable (`chmod +x Revela-<version>-x86_64.AppImage`) and open it. It asks for the C library 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40 or newer).
  - **Flatpak:** `flatpak install --user Revela-<version>-x86_64.flatpak`. Flatpak fetches from Flathub GNOME 51, which it runs on.
- **Building the packages:** the AppImage with `scripts/appimage.sh` (which ends by reading in it, with `scripts/names.py`, the names a screen reader is told in the menus: if that fails, do not publish it) and the Flatpak with the recipe `flatpak/org.koema.Revela.yml`.
  - **What the reading needs:** `kwin_wayland`, `dbus-daemon`, `at-spi2-core`, `python-gobject`, `libei` and the locales `pt_BR.UTF-8` and `en_US.UTF-8`. `scripts/names.py --needs` says what is missing, and `scripts/appimage.sh` asks it before it begins.
  - **Running `scripts/appimage/montar.sh` by itself skips the reading:** run `scripts/names.py <AppImage>` before publishing. The Flatpak is not read.

### Build and test

You need: Rust 1.93 or newer; GTK 4.22 or newer; libheif 1.17 or newer; a Vulkan driver for the graphics card; gettext; `pkg-config`.

```
cargo build --locked
cargo test --locked
```

The tests that use the graphics card fail when there is none. On a machine without one, `REVELA_TESTS_WITHOUT_CARD=1 cargo test --locked` skips them, and each says so.

The tests of the Subject mask fail when the file of its network is missing: `data/masks/subject/subject.bin`, too large for the repository; the `LICENSE` in that folder says how to make it. `REVELA_TESTS_WITHOUT_SUBJECT=1` skips them, and each says so.

The window flows are tests that `cargo test` ignores; `scripts/flows.sh` runs them all, each on a private display with a throwaway home folder (it needs `gtk4-broadwayd`), and says which passed. Run it before calling a change done. What some flows ask for besides is at the top of the script.

### Licence

GPL-3.0 or later. The text is in [`LICENSE`](LICENSE).

RAW files are read by FlashRaw (MIT or Apache-2.0), a dependency fetched by Cargo.

The photos in the screenshots come from Wikimedia Commons: CC0, by Romain Guy, Johannes Plenio and Jebulon; public domain, by Tony Grist, George Chernilevsky, Reggaeman, Alpsdake, Gorgo, Ciar, Adrian Pingstone, Abasaa and Komencanto, modified by ArtMechanic.

</details>
