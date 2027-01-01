---
name: image-gen
description: Generate or edit raster bitmap images (photos, illustrations, hero banners, product/UI mockups, textures, sprites, cutouts) using the built-in image_gen tool.
when-to-use: when the task needs AI-generated or edited bitmap imagery rather than editable vector diagrams (vector-sketch), interactive HTML widgets (generative-ui), mermaid charts, or repo-native SVG/HTML/CSS assets
---
# image-gen

Generate or edit raster bitmap images with the built-in `image_gen` tool using the user's configured image model. Read `tool://image_gen` before first use to inspect the live schema, active default model, optional model overrides, and protocol capabilities.

## When to use vs other visual tools

- **Use `image_gen`** for raster/bitmap visuals: photography, illustrations, hero banners, product or packaging mockups, game sprites/textures, concept art, visual UI mockups, transparent cutouts, and editing or restyling existing images.
- **Do NOT use `image_gen`** for editable architecture/flow/wireframe diagrams or screenshot annotations (`vector-sketch`), interactive UI demos/calculators/charts (`generative-ui`), sequence/gantt/git graphs (`mermaid`), or small edits to existing repo-native SVG, HTML/CSS, or vector icon/logo systems.
- If the user explicitly asks for a raster asset (photo, illustration, banner, texture, sprite), use `image_gen` rather than substituting crude SVG/HTML placeholders.

## Decision tree

Evaluate two independent questions before calling `image_gen`:

1. **Intent — `generate` vs `edit`:**
   - **Generate**: creating a new image from text alone, or creating a new image guided by reference images for style, mood, palette, or composition.
   - **Edit**: modifying an existing image while explicitly preserving selected parts (subject, pose, framing, layout, lighting, or identity).
   - Assume `generate` unless the user clearly asks to modify an existing image.
2. **Execution — single asset vs multiple assets/variants:**
   - **Distinct assets** (e.g. hero banner + 3 feature illustrations): issue one `image_gen` call per distinct asset with its own tailored prompt.
   - **Variants of one prompt**: use `n` (`2`-`4`) only when exploring variations of the same prompt.

## Save-path & delivery policy

- **Previews, brainstorming, or read-only modes (Ask / Plan)**: omit `output_path`. Outputs save under `artifact://images/` and display inline immediately.
- **Project-bound assets**: pass `output_path` (e.g. `assets/hero.png`), or iterate in `artifact://images/` first and save/copy the chosen final asset into the workspace, then update consuming code/references. Never leave a project-referenced asset only in `artifact://images/`.
- **Non-destructive default**: do not silently overwrite existing project images unless explicitly requested; use versioned sibling filenames (e.g. `hero-v2.png`, `icon-edited.png`).
- **No duplicate Markdown echo**: the tool UI already renders generated images inline. Do not repeat them as Markdown images in your reply unless embedding them into a document.

## Editing & reference images

- Pass `reference_images` (up to 5 entries) for edits or reference-guided generation. Entries may mix:
  - local filesystem paths (inspect unviewed local files with `read` first)
  - `artifact://...` URIs (prefer the lossless `artifact://images/...` URI when iterating on an earlier generation)
  - `#N` (user image N in this session, numbered from 1 across messages; use the image label)
  - `recent:N` (the N-th most recent image in the conversation; `1` = latest)
- **Label every input image by index and role** in the prompt (e.g. `Input images: Image 1: edit target; Image 2: style reference`) so the model never confuses style guidance with the base canvas.
- **State invariants explicitly on every edit iteration** (e.g. `Change only the jacket to deep navy; keep face, pose, hands, lighting, and background unchanged`) to prevent multi-turn drift.

## Transparent backgrounds & protocol capabilities

Check `tool://image_gen` for the active model's protocol before promising native alpha transparency:

- **OpenAI-compatible models supporting transparency** (e.g. `gpt-image-1` / `gpt-image-1.5`): pass `background: "transparent"` (requests PNG with native alpha). Describe an isolated subject with crisp edges, generous padding, and no cast shadow or background clutter.
- **Gemini native models (Nano Banana) and models without native alpha**: `background: "transparent"` is ignored by the API and returns an opaque image.
  - If another enabled image model listed in `tool://image_gen` supports native transparency, you may select it via `model` or ask the user.
  - Otherwise, generate on a perfectly flat, uniform, shadow-free chroma-key backdrop (default `#00ff00`; use `#ff00ff` for green subjects) with no gradients, reflections, or floor plane, and remove the backdrop locally if a real alpha PNG is needed. For complex hair, fur, glass, smoke, or soft shadows, tell the user upfront rather than shipping fringed cutouts.

## Prompt craft (Specificity Policy)

Write clear, concrete natural language that works across modern multimodal image models (OpenAI GPT Image and Google Gemini / Nano Banana):

- **Specificity Policy**:
  - If the user's request is already specific and detailed, preserve every requirement faithfully and only organize it cleanly — **do not invent** unrequested objects, characters, brands, slogans, color palettes, or story beats.
  - If the request is generic, add concise, tasteful scaffolding only where it materially improves output quality (intended use, framing/viewpoint, lighting, concrete textures, usable negative space).
- **Natural language over tag soup**: write cohesive descriptive phrases or labeled lines — never comma-separated buzzword dumps (`4k, trending, masterpiece, ultra-detailed`).
- **Lead with visual intent & layer cleanly**: establish medium/camera/lighting and scene backdrop → subject & action → key materials/textures → exact text → constraints.
- **Prefer positive description**: describe what should appear (`an empty cobblestone street at dawn`) rather than relying only on negatives (`no cars, no people`); reserve short avoid terms for hard guardrails (`no watermark, no extra text`).
- **Exact text**: wrap verbatim strings in double quotes (`Text (verbatim): "..."`) with typography, color, and placement notes; spell uncommon names or brand words letter-by-letter when accuracy is critical.
- **Tool parameters**: choose `aspect_ratio`, `quality`, and `background` cleanly from user intent; omit unspecified parameters to let the model default. Use `quality: "high"` for dense text, infographics, UI mockups, or final deliverables when helpful.

## Shared prompt scaffold

Treat this as flexible scaffolding, not a rigid schema — include only the lines that help, or write cohesive prose inside each field:

```text
Use case: <taxonomy slug>
Asset type: <where the asset will be used>
Primary request: <user's core goal>
Input images: <Image 1: role; Image 2: role> (only when passing reference_images)
Scene/backdrop: <environment, spatial depth, or clean studio backdrop>
Subject: <main focal element, pose/action, proportions>
Style/medium: <photorealistic candid photo / flat illustration / 3D render / etc.>
Composition/framing: <camera lens/angle, framing, focal placement, usable negative space>
Lighting/mood: <light source, direction, time of day, atmosphere>
Color palette: <restrained palette or exact HEX values when specified>
Materials/textures: <concrete surface, fabric, skin, or finish details>
Text (verbatim): "<exact copy>" with font style, placement, and contrast
Constraints: <invariants to keep; hard guardrails such as no watermark, no extra text>
```

### Use-case taxonomy

- **Generate**: `photorealistic-natural`, `product-mockup`, `ui-mockup`, `infographic-diagram`, `scientific-educational`, `ads-marketing`, `productivity-visual`, `logo-brand`, `illustration-story`, `stylized-concept`, `historical-scene`
- **Edit**: `text-localization`, `identity-preserve`, `precise-object-edit`, `lighting-weather`, `background-extraction`, `style-transfer`, `compositing`, `sketch-to-render`

## Inline examples

### Generation example (landing page hero)
```text
Use case: product-mockup
Asset type: landing page hero image
Primary request: minimal hero photograph of a matte ceramic pour-over coffee mug on a warm stone counter
Scene/backdrop: sunlit minimalist kitchen counter fading into soft neutral off-white wall space
Style/medium: photorealistic editorial product photography, shot on an 85mm lens
Composition/framing: wide 16:9 composition with the mug placed slightly right of center, leaving clean negative space on the left for page headline copy
Lighting/mood: soft directional morning window sidelight, gentle natural shadows, calm atmosphere
Materials/textures: fine speckled matte stoneware glaze, subtle steam rising, natural honed limestone grain
Constraints: no logos, no text, no watermark
```

### Edit example (preserving invariants)
```text
Use case: precise-object-edit
Asset type: product photo background replacement
Input images: Image 1: original product photograph (edit target)
Primary request: replace only the studio backdrop with a warm late-afternoon coastal terrace bathed in soft golden sunset light
Constraints: change only the background and harmonize subtle edge reflections; preserve the product's exact shape, proportions, label text, surface finish, and camera perspective unchanged; no extra objects, no extra text, no watermark
```

## Validation loop

1. Image generation typically takes 15-60s; wait for completion rather than retrying prematurely.
2. When multimodal input is enabled, visually inspect the returned preview for subject accuracy, verbatim text spelling, composition, edges/transparency, and edit invariants.
3. If refinement is needed, iterate with **one targeted edit** referencing the lossless `artifact://images/...` URI and repeating critical invariants.
4. Report the final saved path(s) concisely (plus workspace integration details if project-bound).

## Reference map (read on demand)

- `skill://image-gen/references/prompting.md` — deep prompting principles, spatial layering, people/hands/gaze cues, verbatim typography & letter-by-letter spelling, multi-image roles, model/protocol nuances (OpenAI GPT Image vs Google Gemini / Nano Banana), transparent cutout craft, and tips for all 19 use cases.
- `skill://image-gen/references/sample-prompts.md` — ready-to-adapt prompt recipes for all 11 generation use cases, website/game/wireframe/logo asset templates, all 8 editing workflows, and multi-turn character consistency.
