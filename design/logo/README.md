# Pitu logo

The Pitu wordmark ("Slant": a confident oblique, with the "u" in teal) and its icon, "pu". Teal is the Sokmo accent: `#2bcbb4` on dark backgrounds, `#028779` on light; letters are `#f4f6f8` on dark and `#10161c` on light.

## Which file to use

| Need | File |
| --- | --- |
| Wordmark on a dark background | `svg/pitu-dark.svg`, or `png/pitu-dark-{32,64,128,256}.png` (height in px) |
| Wordmark on a light background | `svg/pitu-light.svg`, or `png/pitu-light-{32,64,128,256}.png` |
| Icon on a dark background (transparent) | `svg/icon-dark.svg`, or `png/icon-dark-{16,32,48,64,128,256,512}.png` |
| Icon on a light background (transparent) | `svg/icon-light.svg`, or `png/icon-light-{16,…,512}.png` |
| App icon, avatar or tile | `svg/icon-tile-dark.svg` / `svg/icon-tile-light.svg`, or `png/icon-tile-{dark,light}-{180,192,512,1024}.png` |
| Browser favicon | `svg/favicon.svg` (follows the system theme) and `favicon.ico` (16, 32, 48) |
| Apple touch icon | `png/icon-tile-dark-180.png` |
| GitHub social preview (1280×640) | `png/social-preview-dark.png` or `png/social-preview-light.png` |

## In HTML

```html
<link rel="icon" href="/favicon.ico" sizes="48x48">
<link rel="icon" href="/favicon.svg" type="image/svg+xml">
<link rel="apple-touch-icon" href="/apple-touch-icon.png">
```

```html
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="pitu-dark.svg">
  <img src="pitu-light.svg" alt="Pitu" height="40">
</picture>
```

## Rules

- Keep clear space around the wordmark of at least the height of the `t`.
- Do not recolour, stretch, outline or add effects. Use the dark or light file to suit the background.
- The minimum size is 16px tall for the icon and 20px tall for the wordmark.
- With the Sokmo name, write "Pitu by Sokmo".

Earlier concepts are in `archive/`.
