### Fixed

- **A damaged or truncated SquashFS image says what is wrong.** An image whose inode table or directory table had its first header zeroed opened as an empty volume, and a copy cut short before the end of the volume opened with nothing said. Both now open and list the damage: the source ending before the volume does, and what the driver's audit of the image's metadata tables found. A truncated image still lists the files it holds.
