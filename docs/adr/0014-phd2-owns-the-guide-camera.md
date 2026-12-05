# 0014. PHD2 owns the guide camera, in a profile the operator makes

- Status: Accepted
- Date: 2026-12-05

## Context

Several ZWO cameras are attached. PHD2 stores the camera choice per profile as a position and model name, and opens the first ZWO camera when none is stored. Its event server can select a profile but cannot create one, choose a camera or identify the physical camera.

## Decision

PHD2 owns the guide camera, as [ADR 0004](0004-device-identity-and-roles.md) decides: Postvorta never connects it in INDI. The INDI driver still briefly opens each new camera to read its serial, so the INDI server starts before PHD2 connects. The operator creates the profile, chooses the camera and starts and quits PHD2. Postvorta selects the profile by name, connects it, and checks the profile and the expected frame size. On a mismatch, or if equipment is connected under another profile, it stops and says so. If PHD2 is not running, it stops with a clear message. If the guide camera has the same model name as another attached camera, the setup is unsupported.

## Considered options

- **Operator-made profile, selected by name (chosen).** Uses only the documented protocol.
- **Use whatever is current in PHD2.** Could use the wrong camera silently.
- **Read or edit PHD2's settings.** Depends on an internal format.
- **Postvorta launches PHD2.** Launch and quit behavior on macOS is not verified.

## Consequences

Setup has manual steps. The frame size check is weak: it cannot separate cameras of equal size and happens after the camera is open. Revisit after bench G2, or to check the stored selection through `export_config_settings`.

## References

[Guiding](../03-guiding.md), sections 3 and 5; [`cam_zwo.cpp`](https://github.com/OpenPHDGuiding/phd2/blob/v2.6.14/src/cam_zwo.cpp).
