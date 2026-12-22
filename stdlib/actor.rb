# Red Standard Library — Actor / OTP messaging helpers
# Pure Ruby compiled to portable `stdlib.red.pkg` (ADR-020 / ADR-022).

def red_actor_reply(reply_to, tag, payload)
  send(reply_to, [tag, payload])
end

def red_actor_cast(target, payload)
  send(target, [:cast, payload])
end

def red_actor_send_named(name, payload)
  pid = whereis(name)
  if pid.nil?
    return false
  end
  send(pid, payload)
end

def red_actor_send_with_reply(target, tag, payload)
  send(target, [tag, self_pid, payload])
end

def red_actor_health_reply(reply_to)
  send(reply_to, [:health, :ok])
end

def red_actor_send_after_cast(target, delay_ms, payload)
  send_after(target, delay_ms, [:cast, payload])
end

module Red
  module Actor
    def self.reply(reply_to, tag, payload)
      send(reply_to, [tag, payload])
    end

    def self.cast(target, payload)
      send(target, [:cast, payload])
    end

    def self.send_named(name, payload)
      red_actor_send_named(name, payload)
    end
  end
end
