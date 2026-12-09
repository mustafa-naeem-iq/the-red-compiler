# Standalone Ruby actor ping-pong + OOP example (zero CRuby)

class Order
  def initialize(id)
    @id = id
    @items = []
  end

  def add_item(name)
    @items.push(name)
  end

  def summary
    "order#" + @id.to_s + " count=" + @items.length.to_s
  end
end

def worker(state, msg)
  reply = msg.summary + " ack"
  send(sender_pid, reply)
  state + 1
end

def main(state, msg)
  if state.nil?
    order = Order.new(42)
    order.add_item("red-ir")
    order.add_item("red-dust")
    pid = spawn(:worker, 0)
    send(pid, order)
    "waiting"
  else
    puts("received: " + msg)
    msg
  end
end
