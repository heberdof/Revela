# 0010 koema-revela nativo no KoemaOS; Flatpak e AppImage depois

Data: 2026-12-20
Status: aceita (Q18, Q20)

## Contexto

O KoemaOS usa programas compilados nativamente (o Onda nunca entra por AppImage). Outras distribuições precisam de um pacote que leve as dependências.

## Decisão

- Licença GPL-3.0-or-later; aviso da licença do FlashRaw (MIT ou Apache-2.0) no pacote e no "Sobre".
- No KoemaOS: pacote `koema-revela`, montado da etiqueta do repositório público, como o `koema-onda`.
- Flatpak e AppImage depois de a v0.1 funcionar no KoemaOS. Feitos na 0.1.2: o AppImage é montado sobre o Ubuntu 24.04 (biblioteca C 2.39) com o GTK 4.22 compilado; o Flatpak roda sobre o GNOME 51 e leva a própria `libheif` com o HEVC, que a do runtime não tem.
- Metas medidas na máquina do dono: RAW de 24 MP com a primeira imagem em até 1,5 s; arrastar um controle redesenha no tamanho da tela em até 16 ms; mínimo Vulkan 1.1 e 8 GB de RAM.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Flatpak desde a v0.1 | O alvo primeiro é o KoemaOS. |

## Consequências

A receita do pacote do Arch fica no próprio Revela, em `pacote/arch/PKGBUILD`, para quem usa Arch e derivadas; o KoemaOS monta o `koema-revela` com a mesma receita.
- HEIC e HEIF pela `libheif` do sistema (LGPL), ligada pela crate `libheif-rs` com a API da 1.17, para servir também a distribuições mais velhas: o pacote depende de `libheif`.
