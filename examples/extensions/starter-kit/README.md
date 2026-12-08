# AssetCraft Starter Kit (Example Extension)

This is a zero-dependency Python 3 reference extension targeting **AssetCraft Extension API v1.0**.

It demonstrates all three extension workflows:
1. **Enrich Action (`auto_tag_format`)**: adds tags and notes to selected assets in place (`write_metadata` permission).
2. **Export / Transform Action (`create_svg_card`)**: generates a derived SVG card for each selected asset (`produce_files` permission) — saved alongside the original file in **Linked** libraries, or imported straight into the `.assetcraft` package in **Managed** libraries.
3. **Asset Source (`starter_svgs`)**: searches and downloads offline SVG templates — asking for a destination folder in **Linked** libraries, or importing directly in **Managed** libraries.

## Quick Try

Copy this `starter-kit/` folder into your AssetCraft extensions directory (open **Extensions… → Open folder** in the Desktop app, or run `assetcraft-cli ext-list` to see the path), then enable `com.assetcraft.starter-kit`.

For the full specification, see the **AssetCraft Extension Developer Documentation (`v1.0`)**.
