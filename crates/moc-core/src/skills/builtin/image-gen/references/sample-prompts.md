# Sample Image Prompts (Copy & Adapt)

Ready-to-adapt prompt recipes for the built-in `image_gen` tool.

Use these as structural starting points, **not** as the default amount of embellishment to add to every user request:
- Always preserve user-provided requirements faithfully.
- Only add scaffolding according to the Specificity Policy in `SKILL.md`.
- Parameter hints in parentheses (such as `aspect_ratio`, `quality`, `background`) are passed as `image_gen` tool arguments, not inside `prompt`.

For underlying principles (spatial layering, positive phrasing, multi-image roles, protocol nuances, iteration), read `skill://image-gen/references/prompting.md`.

---

## Generate (11 Use Cases)

### photorealistic-natural
Suggested params: `aspect_ratio: "3:2"`
```text
Use case: photorealistic-natural
Primary request: candid photograph of an elderly fisherman on a small wooden boat untangling a salt-worn net
Scene/backdrop: misty coastal harbor water stretching into soft morning fog in the background
Subject: weathered sailor leaning slightly over the gunwale, focused downward gaze, calloused hands working the rope knots naturally
Style/medium: photorealistic documentary photograph, shot on a 50mm lens
Composition/framing: eye-level medium close-up with natural off-center framing and shallow depth of field
Lighting/mood: soft overcast coastal daylight, muted natural color balance, subtle 35mm film grain
Materials/textures: genuine skin wrinkles and pores, damp knitted wool sweater, rough braided hemp net, chipped painted boat timber
Constraints: candid unposed moment; authentic natural tones; no glossy studio retouching, no watermark
```

### product-mockup
Suggested params: `aspect_ratio: "4:3"` or `"1:1"`, `quality: "high"`
```text
Use case: product-mockup
Primary request: studio product photograph of a matte charcoal-black aluminum skincare bottle with a minimal off-white label
Scene/backdrop: seamless light warm-gray studio cyclorama fading softly into clean white
Subject: single centered cylindrical bottle standing upright with a subtle grounded reflection on a smooth matte surface
Style/medium: high-end commercial product photography, crisp macro detail
Composition/framing: slight three-quarter front angle, centered with generous clean margin around the silhouette
Lighting/mood: diffused dual softbox lighting creating crisp edge rim highlights and gentle controlled shadows
Materials/textures: fine bead-blasted matte black anodized metal, uncoated textured paper label with sharp black ink
Constraints: clean original unbranded packaging; no third-party trademarks, no extra props, no watermark
```

### ui-mockup
Suggested params: `aspect_ratio: "9:16"` (mobile) or `"16:9"` (desktop), `quality: "high"`
```text
Use case: ui-mockup
Asset type: mobile app home screen
Primary request: clean mobile app home screen for a local farmers market showcasing nearby vendors and seasonal daily specials
Style/medium: realistic shippable product UI design, crisp vector-sharp typography and photography thumbnails, flat clean surfaces (not stylized 3D concept art)
Composition/framing: vertical mobile viewport with clear hierarchy: compact location header, search bar, horizontal category pills, featured seasonal produce card, and a two-column vendor list below
Color palette: warm off-white surface (#FAF8F5), deep forest green accent (#1F5C3B), charcoal body text
Constraints: practical real-world layout, legible realistic copy, generous whitespace, no floating decorative elements, no lorem ipsum gibberish, no watermark
```

### infographic-diagram
Suggested params: `aspect_ratio: "2:3"` or `"9:16"`, `quality: "high"`
```text
Use case: infographic-diagram
Primary request: clean technical infographic explaining how an automatic espresso machine brews coffee from beans to cup
Scene/backdrop: clean warm-white matte poster background
Subject: top-to-bottom schematic flow connecting six clearly illustrated stages with crisp directional arrows: bean hopper -> conical burr grinder -> brew group -> thermoblock boiler -> water tank -> drip tray and espresso cup
Style/medium: modern flat editorial vector-style infographic with crisp outlines, clear callout lines, and consistent iconography
Composition/framing: vertical poster layout with balanced margins and generous breathing room around each label
Text (verbatim): "Bean Hopper", "Grinder", "Brew Group", "Boiler", "Water Tank", "Drip Tray" — clean bold sans-serif labels in dark slate with high contrast
Constraints: render each label verbatim and legible; accurate logical flow; no extra decorative text, no logos, no watermark
```

### scientific-educational
Suggested params: `aspect_ratio: "16:9"`, `quality: "high"`
```text
Use case: scientific-educational
Primary request: clear high-school biology explainer diagram titled "Cellular Respiration at a Glance"
Scene/backdrop: crisp white classroom handout canvas
Subject: simplified cross-section of a eukaryotic cell showing glucose entering glycolysis in the cytoplasm, pyruvate entering the mitochondrion for the Krebs cycle, and the electron transport chain along the inner membrane producing energy
Style/medium: flat scientific textbook diagram with distinct color-coded pathways, crisp directional arrows, and clean readable icons
Composition/framing: landscape 16:9 slide layout reading cleanly left-to-right with scan-friendly whitespace
Text (verbatim): "Cellular Respiration at a Glance", "Glucose", "Pyruvate", "Glycolysis", "Krebs Cycle", "Electron Transport Chain", "ATP", "NADH", "FADH2", "CO2", "O2", "H2O"
Constraints: scientifically coherent pathways; legible medium-to-large labels; clean uncluttered styling; no watermark
```

### logo-brand
Suggested params: `aspect_ratio: "1:1"` (add `background: "transparent"` on OpenAI models if transparent PNG is requested)
```text
Use case: logo-brand
Primary request: original minimalist brand mark for "Field & Flour", a neighborhood artisan bakery
Scene/backdrop: flat solid warm ivory background (#FAF7F2)
Subject: single centered geometric wheat-ear emblem seamlessly integrated with clean balanced brand typography underneath
Style/medium: flat vector logo design, clean crisp shapes, timeless minimal identity
Composition/framing: centered mark with generous equal padding on all sides and a silhouette that stays recognizable at small favicon sizes
Color palette: deep espresso brown (#2B1E17) and muted wheat gold (#C89B54)
Text (verbatim): "Field & Flour" in refined geometric serif typography below the emblem
Constraints: flat solid colors only, no gradients, no 3D bevels, no paper/sign mockups, no third-party trademarks, no watermark
```

### illustration-story
Suggested params: `aspect_ratio: "3:4"` or `"1:1"`
```text
Use case: illustration-story
Primary request: wordless 4-panel comic strip about a curious orange tabby cat left alone at home for the afternoon
Scene/backdrop: the same sunlit cozy apartment living room with a green sofa and window plant maintained consistently across all four panels
Subject: Panel 1 (top-left): cat watches the front door close with wide alert eyes; Panel 2 (top-right): cat stretches luxuriously across the sunlit sofa cushions; Panel 3 (bottom-left): cat bats playfully at a stray yarn ball on the rug; Panel 4 (bottom-right): hearing keys at the door, cat sits upright by the entryway pretending to have waited politely all day
Style/medium: warm hand-inked storybook watercolor illustration with soft textured paper grain
Composition/framing: 2x2 grid of four equal crisp-bordered panels with clean white gutters and instantly readable poses
Constraints: completely wordless (no speech bubbles or captions), consistent cat markings and room layout across every panel, no watermark
```

### stylized-concept
Suggested params: `aspect_ratio: "16:9"`
```text
Use case: stylized-concept
Primary request: cavernous orbital hangar interior with towering weathered steel support ribs and low drifting atmospheric mist
Scene/backdrop: vast industrial bay receding into cool blue-gray depth haze, catwalks and distant beacon lights establishing huge scale
Subject: a compact utilitarian white-and-ochre shuttle resting on the landing pad near the lower-center foreground
Style/medium: cinematic painterly sci-fi concept art with grounded industrial realism
Composition/framing: dramatic wide-angle low camera looking slightly upward to emphasize vertical scale
Lighting/mood: cool volumetric sunlight shafts slicing down through high skylight vents across warm amber hangar deck lights
Materials/textures: scuffed painted hull plates, damp concrete floor reflections, oxidized structural steel
Constraints: original utilitarian markings only; no legible text, no third-party logos, no watermark
```

### ads-marketing
Suggested params: `aspect_ratio: "3:4"` or `"2:3"`, `quality: "high"`
```text
Use case: ads-marketing
Primary request: editorial campaign poster for an independent contemporary streetwear label called "Thread"
Scene/backdrop: sunlit architectural concrete plaza in late afternoon with clean brutalist lines and open sky above
Subject: three stylish friends walking casually together in relaxed layered outerwear, natural candid energy and authentic posture
Style/medium: polished editorial youth fashion campaign photography, shot on medium-format film
Composition/framing: vertical ad composition with the trio framed in the lower two-thirds and clean open sky/concrete upper space reserved for the headline
Lighting/mood: warm golden-hour sidelight, energetic yet understated tone, rich natural contrast
Text (verbatim): "Yours to Create." — crisp uppercase white grotesk sans-serif headline set cleanly in the upper negative space
Constraints: render the tagline verbatim exactly once; clean legible typography; no extra subcopy, no unrelated brand logos, no watermark
```

### productivity-visual
Suggested params: `aspect_ratio: "16:9"`, `quality: "high"`
```text
Use case: productivity-visual
Asset type: executive pitch-deck slide
Primary request: single modern investor slide titled "Market Opportunity" showing market sizing and multi-year growth
Scene/backdrop: crisp pure white 16:9 slide canvas
Style/medium: minimal editorial consulting-grade presentation slide, razor-sharp sans-serif typography, flat vector charts
Subject: left half displays three clean nested concentric circles (TAM, SAM, SOM) with sharp callout labels; right half displays a minimalist vertical bar chart showing steady revenue growth from 2021 to 2026
Composition/framing: balanced two-column grid with generous outer margins, top-left title, and subtle footnote aligned bottom-left
Color palette: deep slate text (#111827), muted navy primary (#1E3A8A), soft steel blue accents (#60A5FA), subtle light gray gridlines
Text (verbatim): "Market Opportunity", "TAM: $42B", "SAM: $8.7B", "SOM: $340M", "2021", "2022", "2023", "2024", "2025", "2026", "Internal analysis"
Constraints: every label crisp and verbatim; clean data hierarchy; zero stock photography or clip art; no watermark
```

### historical-scene
Suggested params: `aspect_ratio: "3:2"`
```text
Use case: historical-scene
Primary request: candid documentary wide shot of a lively outdoor music festival crowd gathered in a grassy field in Bethel, New York on August 16, 1969
Scene/backdrop: rolling rural green meadow under scattered summer clouds with a timber-framed outdoor festival stage and canvas tents visible in the distance
Subject: hundreds of young attendees sitting on woven blankets and standing together in authentic late-1960s denim, patterned cotton shirts, headbands, and vintage acoustic instruments
Style/medium: photorealistic archival 35mm Kodachrome documentary photograph with subtle natural grain and period color rendition
Composition/framing: eye-level wide-angle shot capturing foreground listeners and deep crowd perspective toward the stage
Lighting/mood: warm hazy late-summer afternoon sunlight, authentic candid atmosphere
Constraints: strictly 1969-accurate clothing, hairstyles, tents, and gear; exclusively period-appropriate objects (completely free of modern phones, LEDs, or contemporary branding); no watermark
```

---

## Asset-Type Templates & Examples

### Website assets template
```text
Use case: <photorealistic-natural|stylized-concept|product-mockup|infographic-diagram|ui-mockup>
Asset type: <landing page hero / feature illustration / blog header>
Primary request: <short goal>
Scene/backdrop: <environment or restrained abstract surface>
Subject: <main focal element>
Style/medium: <photo / flat editorial illustration / matte 3D render>
Composition/framing: <wide/centered; call out negative space for page copy if needed>
Lighting/mood: <soft / directional / calm / energetic>
Color palette: <brand palette or muted neutral tones>
Constraints: <clean margin for UI; no text unless requested; no logos; no watermark>
```

#### Website example: minimal hero background (`aspect_ratio: "16:9"`)
```text
Use case: stylized-concept
Asset type: landing page hero background
Primary request: minimal abstract architectural background with softly layered translucent glass curves and gentle tonal gradient
Style/medium: refined matte editorial 3D abstract render with subtle fine paper-like grain
Composition/framing: wide 16:9 composition with soft sculptural forms clustered toward the right edge, leaving clean open negative space on the left for headline typography
Lighting/mood: soft diffused studio glow, calm modern feel
Color palette: warm alabaster (#F8F7F4), soft stone gray (#E5E2DC), whisper of muted slate blue (#CBD5E1)
Constraints: no text, no logos, no harsh clutter, no watermark
```

#### Website example: feature section illustration (`aspect_ratio: "4:3"`)
```text
Use case: stylized-concept
Asset type: SaaS feature section illustration
Primary request: clean abstract visual metaphor of connected modular blocks flowing smoothly through a structured pipeline
Scene/backdrop: clean subtle off-white canvas with very faint matte texture
Style/medium: refined flat isometric editorial illustration with soft diffused shadows and restrained contrast
Composition/framing: centered sculptural cluster with generous open margin on all sides
Color palette: muted slate, warm ivory, and one restrained cobalt accent (#2563EB)
Constraints: no text, no logos, no watermark
```

#### Website example: blog header image (`aspect_ratio: "16:9"`)
```text
Use case: photorealistic-natural
Asset type: editorial blog header photograph
Primary request: top-down flat lay of an open linen notebook, brass fountain pen, and half-full ceramic espresso cup on a warm timber desk
Scene/backdrop: natural oiled oak tabletop with fine wood grain
Style/medium: photorealistic editorial lifestyle photograph, natural film color
Composition/framing: wide 16:9 overhead crop with objects arranged cleanly along the right and bottom thirds, leaving calm open wood surface on the upper-left for title overlay
Lighting/mood: soft natural morning window sidelight with gentle elongated shadows
Constraints: blank/unbranded notebook pages, no readable text, no logos, no watermark
```

### Game assets template
```text
Use case: stylized-concept
Asset type: <game environment concept art / character concept / game UI icon / seamless tileable texture>
Primary request: <biome / character / icon / material>
Scene/backdrop: <setting or neutral showcase backdrop>
Subject: <main focal element(s) and key silhouette features>
Style/medium: <painterly / stylized PBR / crisp hand-painted game UI / pixel art>
Composition/framing: <wide establishing / neutral hero turnaround / centered icon / orthographic top-down>
Lighting/mood: <time of day, lighting direction, atmosphere>
Constraints: <strong silhouette; seamless edges if tileable; no text; no watermark>
```

#### Game example: character concept (`aspect_ratio: "2:3"`)
```text
Use case: stylized-concept
Asset type: game character concept art
Primary request: full-body concept render of a resourceful desert scout in layered weather-worn travel gear
Scene/backdrop: clean neutral warm-gray studio concept backdrop with subtle grounded floor shadow
Subject: agile scout wearing a draped sand-colored dust cloak, stitched leather cross-body satchel, wrapped forearm guards, brass compass, and sturdy desert boots
Style/medium: stylized semi-realistic game character painting with crisp material definition
Composition/framing: full body visible from head to boots in a natural confident three-quarter standing pose, clear readable silhouette
Lighting/mood: soft neutral studio key light with warm subtle rim light so costume details read clearly
Constraints: original design, clean uncluttered background, no text, no watermark
```

#### Game example: UI icon (`aspect_ratio: "1:1"`, `background: "transparent"` on OpenAI models)
```text
Use case: stylized-concept
Asset type: RPG inventory UI icon
Primary request: hand-painted round oak-and-iron buckler shield icon etched with a subtle glowing teal rune ring
Scene/backdrop: isolated subject centered on a clean plain backdrop with generous margin
Style/medium: crisp hand-painted fantasy game UI icon with strong value contrast and specular iron highlights
Composition/framing: centered straight-on icon with clear unmistakable silhouette readable even at 64x64px
Constraints: single isolated object only, no background scenery, no text, no watermark
```

#### Game example: seamless tileable texture (`aspect_ratio: "1:1"`)
```text
Use case: stylized-concept
Asset type: seamless tileable PBR-style game texture
Primary request: flat orthographic top-down texture of hand-hewn weathered desert sandstone blocks with subtle sandy mortar joints
Scene/backdrop: edge-to-edge surface material only
Style/medium: realistic stylized game environment texture, crisp micro-grain and subtle chipped block edges
Composition/framing: strictly orthographic straight-down view with evenly distributed medium-scale variation and zero strong focal landmarks
Lighting/mood: completely flat, even, diffuse neutral lighting with no directional cast shadows or vignette
Constraints: seamlessly tileable on all four edges, uniform exposure across edges, no text, no watermark
```

### Wireframe template
```text
Use case: ui-mockup
Asset type: <desktop / mobile> low-fi wireframe
Primary request: <page or multi-screen flow to lay out>
Style/medium: clean low-fidelity grayscale UX wireframe on white canvas, thin dark-gray boxes and crisp sans-serif section labels
Composition/framing: <landscape desktop / portrait mobile> layout with clear grid and spacing
Subject: <ordered list of sections, columns, and primary controls>
Constraints: strictly grayscale wireframe only, clean legible block labels, no real photographs, no brand colors or logos, no watermark
```

#### Wireframe example: pricing page (`aspect_ratio: "16:9"`, `quality: "high"`)
```text
Use case: ui-mockup
Asset type: SaaS pricing page wireframe
Primary request: low-fidelity desktop wireframe of a SaaS pricing page with billing toggle, three plan tiers, comparison matrix, and FAQ accordion
Style/medium: crisp grayscale UX wireframe diagram on pure white background with thin neutral-gray borders and placeholder icon boxes
Subject: top navigation bar; centered headline and Monthly/Annual toggle; three side-by-side pricing tier cards with highlighted middle tier and CTA buttons; clean feature comparison table; collapsible FAQ list; compact footer
Composition/framing: structured 12-column landscape desktop layout with consistent vertical rhythm
Constraints: strictly grayscale, clear legible structural labels, no real photography, no decorative color or logos, no watermark
```

### Logo template
```text
Use case: logo-brand
Asset type: <symbol mark / monogram / wordmark>
Primary request: <core visual concept>
Style/medium: flat vector identity mark, minimal geometric precision
Composition/framing: single centered mark on a clean solid backdrop with generous equal margins and crisp silhouette
Color palette: <1-2 high-contrast flat colors>
Text (verbatim): "<exact name>" (include only when text is requested)
Constraints: flat colors only, no gradients, no 3D mockups, no decorative flourishes, no watermark
```

#### Logo example: monogram (`aspect_ratio: "1:1"`)
```text
Use case: logo-brand
Asset type: geometric monogram logo
Primary request: refined interlocking monogram combining the uppercase letters "A" and "V" into a balanced symmetrical emblem
Scene/backdrop: flat pure white background
Style/medium: flat minimalist vector logo mark, crisp architectural line weights
Composition/framing: single centered mark with generous even margins and clean negative space
Color palette: solid matte black on pure white
Text (verbatim): "AV" (interlocking monogram only, no extra words)
Constraints: flat solid black only, no gradients, no 3D shading, no stationery mockup, no watermark
```

---

## Edit (8 Use Cases + Character Consistency)

Always pass the source image(s) via `reference_images` (preferring lossless `artifact://images/...` URIs for earlier generations) and map each image by 1-based index inside the prompt.

### text-localization
Suggested params: `quality: "high"`
```text
Use case: text-localization
Input images: Image 1: original English infographic (edit target)
Primary request: replace only the six English callout labels "Bean Hopper", "Grinder", "Brew Group", "Boiler", "Water Tank", and "Drip Tray" with their Spanish equivalents "Tolva", "Molino", "Grupo de infusión", "Caldera", "Depósito de agua", and "Bandeja de goteo"
Constraints: change only the specified text strings; preserve exact layout, font style, text alignment, icon positions, colors, arrows, and illustration details unchanged; no extra words or reflow clutter; no watermark
```

### identity-preserve
```text
Use case: identity-preserve
Input images: Image 1: portrait photograph of the person (identity and scene anchor); Image 2: tailored olive linen blazer photograph (garment reference)
Primary request: replace only the person's outer jacket in Image 1 with the olive linen blazer from Image 2
Constraints: strictly preserve the person's face, expression, hair, body proportions, pose, hands, and identity from Image 1; keep the background, camera angle, and natural window lighting unchanged; match garment folds, shadows, and color grading naturally to Image 1; no extra accessories or text
```

### precise-object-edit
```text
Use case: precise-object-edit
Input images: Image 1: dining room interior photograph (edit target)
Primary request: replace only the four white plastic dining chairs around the table with mid-century warm walnut bentwood chairs
Constraints: preserve camera perspective, wooden dining table, rug, wall artwork, window daylight direction, and realistic floor contact shadows; keep all surrounding objects and room geometry unchanged; no extra items or text
```

### lighting-weather
```text
Use case: lighting-weather
Input images: Image 1: daytime street cafe photograph (edit target)
Primary request: transform the time of day and weather into a tranquil blue-hour winter dusk with gentle falling snowflakes and warm amber light glowing from the cafe windows onto damp cobblestones
Constraints: change only lighting, sky, atmosphere, and subtle snow accumulation; strictly preserve building architecture, signage, camera framing, perspective, and every subject's position unchanged; no added people or text
```

### background-extraction (native alpha — OpenAI models)
Suggested params: `background: "transparent"`
```text
Use case: background-extraction
Input images: Image 1: original product photograph (edit target)
Primary request: cleanly isolate only the product from Image 1 onto a true transparent background
Constraints: preserve the product's exact shape, proportions, colors, material finish, and verbatim label text without restyling; crisp clean cutout edges with no background remnants, halos, floor plane, or cast shadow; generous padding around the silhouette
```

### background-extraction (non-alpha fallback — Gemini / models ignoring `background`)
```text
Use case: background-extraction
Input images: Image 1: original product photograph (edit target)
Primary request: cleanly isolate only the product from Image 1 onto a perfectly flat, uniform solid #00ff00 chroma-key green background for clean local background removal
Constraints: background must be one completely uniform #00ff00 color with zero shadows, gradients, reflections, floor plane, texture, or lighting falloff; never introduce #00ff00 onto the product itself; preserve the product's exact silhouette, material finish, and verbatim label text without restyling; crisp edges and generous padding
```

### style-transfer
```text
Use case: style-transfer
Input images: Image 1: bold woodblock-print artwork (style, palette, and texture reference only)
Primary request: create a new scene depicting a solitary cyclist riding along a coastal cliff road at sunset rendered in the exact visual style of Image 1
Constraints: adopt Image 1's carved woodblock linework, restrained color palette, and paper grain texture while depicting an entirely new cyclist and coastal scene; do not copy objects or layout from Image 1; no text, no watermark
```

### compositing
```text
Use case: compositing
Input images: Image 1: sunlit wooden living room desk scene (base canvas); Image 2: ceramic stoneware table lamp (object to insert)
Primary request: place the ceramic lamp from Image 2 onto the right corner of the wooden desk in Image 1 at realistic natural scale
Constraints: preserve Image 1's camera angle, framing, and all existing objects unchanged; match Image 1's soft left-side window lighting, color temperature, wood surface reflection, and natural cast shadow beneath the lamp base; no extra elements or text
```

### character-consistency (multi-turn anchor workflow)
Suggested params: pass the lossless `artifact://images/...` URI from the prior approved frame as `reference_images`
```text
Use case: identity-preserve
Input images: Image 1: approved character anchor illustration from previous scene
Primary request: continue the storybook with the exact same young forest courier character now kneeling gently in a snowy pine clearing to offer a lantern toward a curious red fox
Scene/backdrop: quiet snow-dusted pine forest clearing at twilight with soft blue shadows on fresh snow
Style/medium: identical hand-painted storybook watercolor medium, line weight, and warm color harmony as Image 1
Constraints: do not redesign the character; strictly preserve facial features, hairstyle, coat design, scarf colors, proportions, and gentle expression from Image 1; no text, no watermark
```

### sketch-to-render
```text
Use case: sketch-to-render
Input images: Image 1: hand-drawn architectural pen sketch (layout and perspective anchor)
Primary request: transform the line sketch in Image 1 into a photorealistic architectural photograph
Scene/backdrop: crisp late-morning natural daylight under a clear pale blue sky with realistic surrounding greenery
Style/medium: photorealistic architectural photography, shot on a 24mm tilt-shift lens
Materials/textures: board-formed architectural concrete, warm cedar soffits, clear low-iron floor-to-ceiling glazing with subtle sky reflections
Constraints: faithfully preserve the sketch's exact spatial layout, massing, window proportions, and camera perspective; do not invent extra structures, people, or text; no watermark
```
