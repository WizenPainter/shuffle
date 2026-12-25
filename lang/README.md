# Translations

Shuffle is written in English. The other languages are in this folder, one file each.

| Language | File | Checked by a native speaker |
|---|---|---|
| 简体中文 | [zh-Hans.po](zh-Hans.po) | not yet |
| Español | [es.po](es.po) | not yet |
| Français | [fr.po](fr.po) | not yet |
| Deutsch | [de.po](de.po) | not yet |
| 日本語 | [ja.po](ja.po) | not yet |
| Português (Brasil) | [pt-BR.po](pt-BR.po) | not yet |

**These translations were made with AI**, so some of them will be wrong or sound odd. The developer is still learning Chinese and can't judge most of them. If you speak one of these languages, corrections are welcome and encouraged, even a single word.

## Correct something

- **Quickest:** [open an issue](https://github.com/WizenPainter/shuffle/issues/new) with the text you see and what it should say.
- **Or edit the file:** open it above, click the pencil, change the `msgstr` line and propose the change. You don't need to know any programming.

```
msgid "Copied {items}"
msgstr "已拷贝 {items}"
```

- Leave the `msgid` line as it is.
- Keep every `{name}`: Shuffle puts a value there. You can move it.
- Keep `\n` (a new line) and any space at the start or end.
- An empty `msgstr` shows the English text.
- Use the words macOS itself uses in your language.
- `%b %e, %Y %l:%M %p` is the format of dates: write the one your language uses ([what the letters mean](https://docs.rs/chrono/latest/chrono/format/strftime/index.html)).

When someone who speaks the language has read through a whole file, its Beta badge goes away.

## Add a language

1. Add it to `LANGUAGES` in `src/lang.rs` and to `CFBundleLocalizations` in `make_app.sh`, and create an empty `lang/<code>.po`.
2. `cargo test --release update_translations -- --ignored` fills the file with every text.
3. Translate, then run `cargo test --release translations`.

Run step 2 also after changing any text in the source.
