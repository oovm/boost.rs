from pathlib import Path
import sys
source=Path(sys.argv[1]); output=Path(sys.argv[2]); output.mkdir(parents=True,exist_ok=True)
files=sorted(source.rglob('*.v'))
assert files
for file in files:
    relative=file.relative_to(source).as_posix()
    destination=output/relative
    destination.parent.mkdir(parents=True,exist_ok=True)
    destination.write_bytes(file.read_bytes().replace(b'\r\n',b'\n'))
header='// Generated from the standard library foundation sources.\n'
entries=''.join('    ("'+file.relative_to(source).as_posix()+'", include_str!("'+file.relative_to(source).as_posix()+'")),\n' for file in files)
(output/'sources.rs').write_text(header+'pub(super) const SOURCES: &[(&str, &str)] = &[\n'+entries+'];\n',encoding='utf-8',newline='\n')
