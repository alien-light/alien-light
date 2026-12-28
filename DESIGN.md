# Design

This starts from the logo, the one settled part of how Alien Light looks: a chrome alien head whose eyes run from red to blue. Add a rule here when something you built needs it.

## Colour

The lights are the colourful part, so the interface around them stays neutral.

| Name       | Dark      | Light     | Use                              |
| ---------- | --------- | --------- | -------------------------------- |
| Background | `#0b0e14` | `#ffffff` | The page or window               |
| Surface    | `#12151c` | `#eef1f6` | A panel on the background        |
| Text       | `#eef1f6` | `#0b0e14` | Anything you read                |
| Quiet text | `#9aa4b2` | `#4a5262` | A label or a hint                |

Load has its own three colours, from the logo's eyes. Use them only to show load:

| Load | Colour    |
| ---- | --------- |
| Idle | `#2a5cff` |
| Busy | `#a020ff` |
| Full | `#ff1f3a` |

- **Never set text in a load colour.** On the dark background, idle and busy fall short of the 4.5:1 contrast that WCAG AA asks of text.
- **Never let colour carry a meaning alone.** Add a word, a number, or a shape.
- **Give light and dark equal care.** Follow the system's setting.

## Words

- **Say what happened, then what to do.** Write "OpenRGB isn't running. Start it, and Alien Light connects by itself."
- **Tell apart** OpenRGB missing, OpenRGB stopped, and no devices found.
- **Show a device's name as OpenRGB reports it.**

## Movement

- **Fade between colours.** Never flash.
- **Offer a way to turn movement off,** and follow the system's reduced motion setting.

## The website

- **Serve everything from alien-light.com,** fonts included.
- **Keep the logo as it is.** Don't recolour, stretch, or animate it.

## Not decided yet

- The typeface. Oxanium is the favourite, and its licence needs checking before the app ships it.
- Studio's look, which the first screens should settle.
- The tray icon's normal, warning, and error states.
