# Asciidoctor table inputs

The `input = <<~EOS` documents of `test/tables_test.rb` in Asciidoctor v2.0.26
(https://github.com/asciidoctor/asciidoctor/blob/v2.0.26/test/tables_test.rb), one file per
input, numbered in file order and named after the enclosing test. Squiggly-heredoc
indentation is removed; the 6 inputs that interpolate Ruby (`#{...}`) are left out.

They are inputs only: the expected readings come from asciidoctor itself through the
differential (`src/proptests/asciidoctor_diff.rs`), not from the Ruby assertions.

Used under the MIT License of Asciidoctor:

```
MIT License

Copyright (C) 2012-present Dan Allen, Sarah White, Ryan Waldron, and the
individual contributors to Asciidoctor.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
THE SOFTWARE.
```
