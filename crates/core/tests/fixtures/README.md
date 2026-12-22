Compressed with tools other than the ones the tests use, to check against
independent encoders. All hold the same text, `sample.txt`. The ZIP files also
hold `dictionary.txt`, as `map/café.txt`, and most of them an empty file.

- `gnu-gzip.gz`: GNU gzip, `gzip -9`, with a file name in the header
- `python-zlib.zlib`: Python `zlib.compress`, level 6
- `python-dictionary.zlib`: Python `zlib.compressobj` with `dictionary.txt`
  as preset dictionary
- `python-fixed.deflate`: Python, raw deflate, fixed Huffman codes
- `explorer.zip`: Windows Explorer, *Compressed (zipped) folder*
- `powershell5.zip`, `powershell7.zip`: `Compress-Archive` of Windows PowerShell
  5.1, which writes backslashes in names, and of PowerShell 7
- `tar.zip`: the `tar.exe` of Windows, `tar -a -cf`; sizes follow the data
- `python.zip`: Python `zipfile`, written to a stream; ZIP64, a stored entry, a
  bzip2 entry and a comment
