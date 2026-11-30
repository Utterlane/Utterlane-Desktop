# Windows executable icon

`utterlane.ico` is a build-time Windows resource derived from the existing [Utterlane workspace icon](../../crates/iced-app/src/workspace/assets/utterlane-icon.png) under the same [artwork terms](../../docs/mockup-design/README.md#artwork). Regenerate with Pillow if the mark changes:

```python
from PIL import Image

image = Image.open("crates/iced-app/src/workspace/assets/utterlane-icon.png").convert("RGBA")
image.save("assets/windows/utterlane.ico", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
```

The resource adds about 37 KB to each Windows executable. Nothing decodes the helper's icon from within the helper process; Windows reads the resource when it needs to display it.
