# Red Standard Library umbrella — pack once into portable `stdlib.red.pkg`:
#   red pack --name stdlib -o stdlib.red.pkg stdlib/stdlib.rb
#
# Consumed by any Actor-Ruby app with zero re-parsing and zero --watch overhead:
#   red run --pkg stdlib.red.pkg app.rb

require_relative "core"
require_relative "actor"
require_relative "db"
require_relative "web"
