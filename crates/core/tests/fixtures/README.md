Compressed with tools other than the ones the tests use, to check against
independent encoders. All hold the same text, `sample.txt`.

- `gnu-gzip.gz`: GNU gzip, `gzip -9`, with a file name in the header
- `python-zlib.zlib`: Python `zlib.compress`, level 6
- `python-dictionary.zlib`: Python `zlib.compressobj` with `dictionary.txt`
  as preset dictionary
- `python-fixed.deflate`: Python, raw deflate, fixed Huffman codes
