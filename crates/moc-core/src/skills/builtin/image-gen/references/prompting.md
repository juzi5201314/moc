# Image Prompting Best Practices

Deep prompting guidance for the built-in `image_gen` tool across modern natural-language image models (OpenAI GPT Image, Google Gemini / Nano Banana, and OpenAI-compatible image models).

## Contents
- [Core structure & spatial layering](#core-structure--spatial-layering)
- [Specificity policy & augmentation boundaries](#specificity-policy--augmentation-boundaries)
- [Positive phrasing vs hard constraints](#positive-phrasing-vs-hard-constraints)
- [Composition, camera & people](#composition-camera--people)
- [Text rendering & typography](#text-rendering--typography)
- [Input images & reference roles](#input-images--reference-roles)
- [Deliberate iteration & anti-drift invariants](#deliberate-iteration--anti-drift-invariants)
- [Model & protocol nuances](#model--protocol-nuances)
- [Transparent images & cutouts](#transparent-images--cutouts)
- [Use-case tips](#use-case-tips)

---

## Core structure & spatial layering

- **Write descriptive natural language, not tag soup.** Modern multimodal image models understand full sentences and relationships far better than comma-separated keyword lists (`dog, park, sunset, 4k, masterpiece`).
- **Order details predictably**:
  1. Intended use & medium (sets polish level — e.g. editorial photograph, shippable mobile UI, flat vector mark)
  2. Camera, framing & lighting lead-in (e.g. `85mm eye-level portrait in soft overcast daylight`, `top-down flat lay`)
  3. Spatial layers from back to front (`background -> midground -> foreground subject`) so depth and occlusion resolve cleanly
  4. Concrete subject details, materials, and textures
  5. Verbatim text with typography and placement
  6. Invariants & hard constraints
- For complex assets (infographics, multi-subject scenes, UI screens, multi-image edits), short labeled lines improve scannability and instruction adherence without breaking natural prose inside each line.

## Specificity policy & augmentation boundaries

Match augmentation strictly to how specific the user was:

- **Detailed user prompt**: preserve every requirement faithfully and normalize structure. Treat recipes in `skill://image-gen/references/sample-prompts.md` as fully-authored examples, never as permission to pile extra lore onto a specific request.
- **Generic user prompt**: add concise, tasteful scaffolding only where it materially improves quality.

**Allowed augmentations (for generic requests):**
- Framing, camera viewpoint, and lens cues
- Intended-use and polish-level clarity
- Practical layout structure and usable negative space
- Concrete lighting, material, and surface realism supporting the stated subject

**Disallowed augmentations:**
- Unrequested extra characters, props, pets, or background objects
- Unrequested brand names, logos, taglines, color palettes, or narrative twists
- Arbitrary left/right layout commitments unless required by surrounding UI or copy

## Positive phrasing vs hard constraints

- **Describe what IS in the frame first.** Instead of `no cars, no pedestrians, no clutter`, write `an empty, quiet cobblestone street at dawn with clean open pavement`. Positive visual wording improves adherence across both Gemini / Nano Banana and GPT Image, avoiding accidental activation of negated nouns.
- **Keep negative guardrails short and structural.** Reserve brief `no ...` clauses for artifact prevention and invariant enforcement: `no watermark`, `no extra text`, `no logos or trademarks`, `do not alter facial features`.

## Composition, camera & people

- **Photorealism cues**: name `photorealistic` directly when realism is the goal, pair it with real photography language (focal length such as `35mm documentary` or `85mm portrait`, aperture depth of field, natural directional light), and ask for honest real-world texture (skin pores, fabric weave, weathered wood, slight everyday imperfections) instead of synthetic plastic polish.
- **Negative space**: explicitly request clean negative space only when the asset must accommodate page headlines, UI overlays, or margins.
- **People & interactions**: specify body framing (`waist-up`, `full body visible from head to shoes`), gaze direction (`looking slightly off-camera`, `looking down at the notebook`), and physical hand/object contact (`both hands naturally resting on the ceramic mug`) whenever anatomy or posture matters.
- **Color precision**: when brand accuracy matters, name exact HEX codes (e.g. `#1626C7`) alongside plain color names (`deep cobalt blue #1626C7`).

## Text rendering & typography

- Put every literal string in double quotes (`Text (verbatim): "Field & Flour"`) and specify font style (geometric sans-serif, bold condensed serif, handwritten chalk), weight, color, contrast, and exact placement.
- **Spell uncommon, coined, or easily misread words letter-by-letter** when accuracy is critical (e.g. `spelled Q-U-A-R-T-Z-L-A-B`).
- Require verbatim rendering with no extra characters, gibberish sub-captions, or invented footers.
- Use `quality: "high"` for dense text, multi-label infographics, data slides, legends, axes, or small typography.
- Always visually inspect generated text when multimodal input is enabled; fix single spelling defects via a targeted `text-localization` edit rather than re-rolling from scratch.

## Input images & reference roles

- **Never assume every supplied image is an edit target.**
- Explicitly map every entry in `reference_images` by 1-based index and role in the prompt:
  - `Input images: Image 1: base room photo (edit target)`
  - `Input images: Image 1: subject photo (identity anchor); Image 2: jacket reference (garment to transfer)`
  - `Input images: Image 1: watercolor illustration (style and palette reference only; do not copy its scene)`
- **Reference-guided generation**: when input images supply only style, mood, palette, or character consistency for a new scene, state what to borrow and what is brand new.
- **In-place editing**: when preserving an existing image while altering a bounded region or attribute, lock all unchanged elements explicitly.
- **Compositing**: specify spatial placement, relative scale, contact shadows, perspective alignment, and light-direction matching (`place the ceramic lamp from Image 2 onto the wooden side table in Image 1, matching Image 1's warm left-side window light and soft cast shadow`).

## Deliberate iteration & anti-drift invariants

- Start with a clean base prompt rather than cramming five competing requests into one turn.
- When the output is close, **iterate via edit** instead of rewriting from scratch: pass the lossless `artifact://images/...` URI in `reference_images` and request **one targeted change** per turn.
- **Repeat critical invariants on every edit iteration** (`Change only X; keep Y, Z, framing, lighting, and identity unchanged`) because multi-turn edits drift when invariants are omitted in later turns.
- Keep separate concepts in separate `image_gen` calls; use `n` (`2`-`4`) only for variations of a single prompt.

## Model & protocol nuances

Inspect `tool://image_gen` to see which model and protocol are active:

- **OpenAI GPT Image protocol** (`gpt-image-1`, `gpt-image-1.5`, etc.):
  - Excels with both cohesive prose and concise labeled specs.
  - Supports native alpha transparency via `background: "transparent"` (automatically requests PNG output).
  - Supports `quality: "low" | "medium" | "high"`; use `low` for quick concept drafts and `medium`/`high` for final deliverables or dense typography.
  - `aspect_ratio` maps to `1024x1024` (square), `1536x1024` (landscape `16:9`/`3:2`/`4:3`), or `1024x1536` (portrait `9:16`/`2:3`/`3:4`).
- **Google Gemini native image protocol** (Nano Banana / Gemini Image models):
  - Excels with rich natural-language photography/material narration, spatial layering (background -> midground -> foreground), exact HEX colors, multilingual verbatim text, and conversational single-change edits.
  - Passes all 7 `aspect_ratio` values (`1:1`, `16:9`, `9:16`, `4:3`, `3:4`, `3:2`, `2:3`) directly to the model; `quality: "high"` requests `2K` output.
  - **Ignores `background: "transparent"`** at the API layer (outputs are opaque unless post-processed).
- **Other OpenAI-compatible image gateways**:
  - Some upstream models only support text-to-image (rejecting `/images/edits` when `reference_images` is supplied) or have weaker small-text fidelity. Keep text short and legible, and surface upstream capability errors transparently rather than silently fabricating workarounds.

## Transparent images & cutouts

1. **Native alpha path (preferred when available)**: on OpenAI-compatible models supporting `background: "transparent"`, pass `background: "transparent"` and prompt for an isolated centered subject, crisp clean silhouette, generous margin, and no floor shadow or background scenery.
2. **Non-alpha fallback (Gemini / models ignoring `background`)**:
   - Check if another enabled model in `tool://image_gen` supports native transparency; if so, consider selecting it via `model` or asking the user.
   - For simple, opaque, clean-edged subjects (icons, stickers, rigid products), generate on a perfectly flat, uniform, shadow-free solid chroma-key backdrop (`#00ff00` default; `#ff00ff` for green subjects; never use the key color inside the subject; prohibit gradients, reflections, floor planes, and cast shadows), then remove the solid backdrop locally and verify clean edges with no color fringe.
   - For complex translucent or wispy subjects (fine hair, fur, feathers, glass, smoke, liquids, soft drop shadows), inform the user upfront that native alpha transparency requires a transparency-capable model rather than delivering an imperfect chroma-key cutout.

## Use-case tips

### Generate
- `photorealistic-natural`: write as a candid photograph captured in the moment; lead with lens, natural light, and framing; ask for authentic surface texture; avoid glossy stock-photo perfection unless requested.
- `product-mockup`: define material finish (matte, brushed metal, frosted glass), lighting reflections, clean silhouette, and exact verbatim label text + typography.
- `ui-mockup`: state target fidelity upfront (`shippable product UI` vs `low-fi grayscale wireframe`), then detail layout hierarchy, real domain labels, and clean spacing; explicitly specify realistic product UI rather than stylized concept art.
- `infographic-diagram`: define target audience, clear directional flow (top-to-bottom or left-to-right), exact verbatim callout labels, strong figure-ground contrast, and `quality: "high"`.
- `scientific-educational`: specify audience grade level, educational goal, accurate visual relationships, required verbatim labels, crisp arrows, and generous scan-friendly whitespace.
- `logo-brand`: prioritize simplicity, silhouette recognition at small sizes, flat colors, balanced negative space, and centered padding; avoid unrequested 3D bevels, mockups, or decorative clutter.
- `ads-marketing`: write like a focused creative brief — audience, mood, real-world scene, composition with headline zone, and exact tagline rendered once.
- `productivity-visual`: name the exact artifact (pitch-deck slide, comparison visual, workflow poster), provide real labels and figures verbatim, keep typography crisp, and avoid decorative clip-art clutter.
- `illustration-story`: define panel count/order or clear narrative beat, cohesive art medium, and concrete physical actions per character.
- `stylized-concept`: state rendering medium (painterly concept art, claymation, stylized PBR 3D, isometric diorama), atmosphere, and material finish without inventing extra story elements.
- `historical-scene`: state exact era, location, and period-accurate wardrobe, architecture, signage, and props, keeping modern objects completely absent.

### Edit
- `text-localization`: change only the specified text strings; preserve exact layout, font personality, alignment, spacing, colors, imagery, and logos; avoid extra words.
- `identity-preserve`: lock facial features, body proportions, pose, hair, expression, and camera angle; change only the requested outfit/setting and harmonize lighting and shadows.
- `precise-object-edit`: name the exact item to add, remove, or swap; match surrounding surface textures, perspective, reflections, and floor shadows; leave everything else untouched.
- `lighting-weather`: transform only illumination, color temperature, sky, shadows, and weather/atmosphere while preserving subject identity, geometry, and framing.
- `background-extraction`: isolate the subject cleanly without restyling or altering labels; use native `background: "transparent"` where supported or a perfectly flat shadow-free solid chroma-key backdrop otherwise.
- `style-transfer`: state explicitly which style traits to borrow from the reference image (palette, brushwork, grain, line weight) and what new subject/scene to render; prevent reference scene leakage.
- `compositing`: index every input image clearly, describe exact placement and relative scale, and require matched camera perspective, light direction, color grading, and contact shadows.
- `sketch-to-render`: preserve the sketch's exact layout, proportions, and camera perspective while translating lines into believable physical materials and natural lighting without adding unrequested objects.

## Copy/adapt recipes
See `skill://image-gen/references/sample-prompts.md` for complete prompt templates and concrete examples across all 19 use cases.
