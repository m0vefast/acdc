# The runtime every asciidoctor oracle reads with (Glyph DECISIONS 442): loaded first, by
# `asciidoctor -r`, into the `asciidoctor` executable on PATH. Another Ruby or a missing
# highlighter reads some documents otherwise (an id holding a joiner, a highlighted listing),
# so the process stops here and says what it found. `exit!`: the CLI swallows `exit` raised
# inside a required library.
want = 'asciidoctor 2.0.26 on Ruby 4.0 (Unicode 17.0.0) with rouge'
rouge = begin
  require 'rouge'
  true
rescue LoadError
  false
end
unicode = RbConfig::CONFIG['UNICODE_VERSION']
unless Asciidoctor::VERSION == '2.0.26' && RUBY_VERSION.start_with?('4.0.') && unicode == '17.0.0' && rouge
  $stderr.puts "asciidoctor oracle (DECISIONS 442): wants #{want}; found asciidoctor #{Asciidoctor::VERSION} " \
               "on Ruby #{RUBY_VERSION} (Unicode #{unicode})#{rouge ? '' : ', without rouge'} (#{RbConfig.ruby})"
  $stderr.flush
  exit!(1)
end
