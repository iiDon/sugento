# Tool marks

The marks Sugento shows next to an agent's tool (card model pill, chat
header, team popup, Settings Team page, model picker, map circles, Ctrl+K).
All of them are drawn by `brand()` in `src/icons.rs`. Checked 2026-12-17.

| Tool | Shown as | Why |
| --- | --- | --- |
| Codex (OpenAI) | `openai-blossom-white.svg`, OpenAI's Blossom | Allowed by OpenAI's brand page, see below |
| Claude (Anthropic) | Orange "C" badge | Anthropic allows its logos only with approval first |
| Gemini (Google) | Blue "G" badge | Google allows product icons only with approval first |

## OpenAI Blossom (Codex)

- File: `openai-blossom-white.svg`, byte for byte `OpenAI-logos/SVGs/OAI_OpenAI-Blossom_White.svg`
  from the "OpenAI logos" download on <https://openai.com/brand/>
  (zip: <https://assets.ctfassets.net/kftzwdyauwt9/1HZOG40P2AQ264b9J2jklX/c16adce3ceff2f2c98669a1c5e100dd9/OpenAI-logos.zip>).
  SHA-256 of the file: `01d158767c4eec0e47bd617e67759c33da0accd1438be1a8d29dfdb99ce87285`.
- Guidelines: <https://openai.com/brand/> ("How to use our logos" and "Trademark Usage Terms").
- What they allow: "Do use the logo only when it directly relates to OpenAI services" and
  "use the logo exactly as provided". The Blossom "can be used on its own in contexts that
  call for a standalone symbol". Here it only marks that an agent runs on OpenAI's Codex.
- How we follow them:
  - The whole file is drawn, unchanged, in the white it was published in, on the dark theme.
  - The clear space built into the file is kept. On chips the file is drawn bigger than its
    box, so only that empty space reaches past it. Card rows omit the outline around
    Codex models. On the map a plain dark square backs the entire file.
  - It is never joined with text into a lockup, and there is no claim of partnership.
- Why not the Codex logo: the Codex product logo is the Blossom plus the word "Codex", in one
  file that must not be cropped. At 12–16 px the word cannot be read.

## Claude (Anthropic): not used

- Assets: the press kit zip at <https://www.anthropic.com/press-kit> ("Claude Spark - Clay.svg").
- Guidelines: Anthropic Trademark Guidelines, effective 2024-08-01
  (<https://www.anthropic.com/legal/trademark-guidelines>, PDF
  <https://assets.claude.com/f7874b435aabdaee5f836e888b4439b9b56a934b.pdf>):
  "You may only use our trademarks as specifically permitted by us and only in materials we
  approve beforehand."
- So the app keeps the "C" badge until Anthropic approves the use (marketing@anthropic.com).

## Gemini (Google): not used

- Asset: Google hands out product icons through the Partner Marketing Hub, after sign-in. None is bundled.
- Guidelines: Google's brand pages
  (<https://partnermarketinghub.withgoogle.com/brands/google/branding-guidelines/how-to-show-googles-brand/>
  and <https://partnermarketinghub.withgoogle.com/brands/google/use-cases/product-co-branding/>).
  For product icons you "create a Partner Marketing Hub account to find assets and request
  permission through our approval form". For products built on Google APIs: "Use plain text".
- So the app keeps the "G" badge until Google approves the use.

## Adding a mark later

When a company approves, put its official file here, add a `Brand` variant for it in
`src/icons.rs`, and add a section above with the source, the date and what the approval allows.
