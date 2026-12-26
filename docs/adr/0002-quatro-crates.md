# 0002 Workspace de quatro crates, independente do KoemaDE

Data: 2026-12-20
Status: aceita (Q2, Q3, Q16)

## Contexto

O Revela vive como o Onda: privado no repositório atual (`fotos/`), depois num repositório público exclusivo no perfil pessoal do dono. Ele compila sem o KoemaDE.

## Decisão

- `revela-ajustes`: o modelo dos Ajustes, o arquivo `.revela`, a definição dos looks. Sem GPU, testável em qualquer contêiner.
- `revela-abrir`: FlashRaw, formatos comuns, EXIF, ICC.
- `revela-render`: o pipeline wgpu e os shaders WGSL.
- `revela`: o aplicativo GTK e as traduções.
- `revela-mascaras` (2026-12-22): as máscaras automáticas, calculadas no computador, sem rede. Sem GTK; tem o seu próprio dispositivo na placa, separado do da renderização.
- O catálogo ganha a sua crate na v0.2.

## Alternativas

| Alternativa | Por que não |
|---|---|
| Uma crate só | Os testes dos Ajustes passariam a precisar de GPU e de GTK. |
| Uma crate por etapa do pipeline | Divisão sem ganho: as etapas dividem texturas e uniformes. |
| Dentro do workspace do KoemaDE | O Revela é independente, como o Onda. |

## Consequências

`revela-ajustes` não pode depender de `wgpu` nem de `gtk4`. A versão da crate do aplicativo é a versão do Revela.
