# frozen_string_literal: true

require_relative "red_cruby"

module RedCompiler
  QUALITY_CODES = {
    dry: 0,
    primer: 1,
    polished: 2,
    sealed: 3
  }.freeze

  CODE_TO_QUALITY = QUALITY_CODES.invert.freeze

  CMP_OPS = {
    opt_eq: "OPT_EQ",
    opt_neq: "OPT_NEQ",
    opt_lt: "OPT_LT",
    opt_le: "OPT_LE",
    opt_gt: "OPT_GT",
    opt_ge: "OPT_GE"
  }.freeze

  class Engine
    def initialize(slab_path, max_slots: 256, arena_bytes: 2 * 1024 * 1024)
      @handle = RedCompilerNative.open(slab_path, max_slots, arena_bytes)
      raise "failed to open RedCompilerNative slab at #{slab_path}" unless @handle

      @next_slot = 1
      @slot_by_method = {}
      @arity_by_method = {}
      @class_epochs = Hash.new(1)
      @hooked_classes = {}
      @installing_wrapper = {}
    end

    def close
      return unless @handle

      RedCompilerNative.close(@handle)
      @handle = nil
    end

    def quality(klass, method_sym)
      slot_id = @slot_by_method[[klass, method_sym]]
      return :dry unless slot_id

      CODE_TO_QUALITY.fetch(RedCompilerNative.quality(@handle, slot_id), :dry)
    end

    def slot_for(klass, method_sym)
      @slot_by_method[[klass, method_sym]]
    end

    def compile(klass, method_sym, quality: :sealed)
      slot_id = allocate_slot(klass, method_sym)
      install_method_added_hook(klass)
      unbound = klass.instance_method(method_sym)
      min_arity, max_arity = method_arity_range(unbound)
      return false if min_arity < 0 || max_arity > 6

      yarv_text = lower_unbound_method(klass, unbound)
      ns = method_namespace(klass, method_sym)
      epoch = @class_epochs[klass]
      q_code = QUALITY_CODES.fetch(quality)
      chain = const_lookup_chain(klass)

      if RedCompilerNative.matches_active_key(@handle, slot_id, ns, yarv_text, epoch, chain)
        @arity_by_method[[klass, method_sym]] = [min_arity, max_arity]
        install_wrapper(klass, method_sym, [min_arity, max_arity], slot_id)
        return true
      end

      outcome = RedCompilerNative.paint_yarv(@handle, slot_id, ns, yarv_text, epoch, q_code, chain)
      return false unless outcome > 0

      @arity_by_method[[klass, method_sym]] = [min_arity, max_arity]
      install_wrapper(klass, method_sym, [min_arity, max_arity], slot_id)
      true
    end

    def bump_const_epoch
      RedCompilerNative.bump_const_epoch
    end

    def watch(klass, method_sym, primer_at: 2, polished_at: 5, sealed_at: 10)
      slot_id = allocate_slot(klass, method_sym)
      install_method_added_hook(klass)
      unbound = klass.instance_method(method_sym)
      arity = unbound.arity
      raise ArgumentError, "unsupported arity #{arity} for #{klass}##{method_sym}" if arity < 0 || arity > 2

      yarv_text = lower_unbound_method(klass, unbound)
      ns = method_namespace(klass, method_sym)
      epoch = @class_epochs[klass]
      chain = const_lookup_chain(klass)

      if RedCompilerNative.matches_active_key(@handle, slot_id, ns, yarv_text, epoch, chain)
        install_wrapper(klass, method_sym, arity, slot_id)
        return :warm
      end

      orig_sym = :"__red_orig_#{method_sym}_#{slot_id}"
      calls = 0
      engine = self
      handle = @handle
      epoch_map = @class_epochs

      @installing_wrapper[[klass, method_sym]] = true
      begin
        klass.alias_method(orig_sym, method_sym) unless klass.method_defined?(orig_sym, false) || klass.private_method_defined?(orig_sym, false)
        klass.define_method(method_sym) do |*args|
          calls += 1
          if calls == primer_at
            RedCompilerNative.paint_yarv(handle, slot_id, ns, yarv_text, epoch_map[klass], 1, chain)
          elsif calls == polished_at
            RedCompilerNative.paint_yarv(handle, slot_id, ns, yarv_text, epoch_map[klass], 2, chain)
          elsif calls >= sealed_at
            RedCompilerNative.paint_yarv(handle, slot_id, ns, yarv_text, epoch_map[klass], 3, chain)
            engine.send(:install_wrapper, klass, method_sym, arity, slot_id)
          end
          __send__(orig_sym, *args)
        end
      ensure
        @installing_wrapper.delete([klass, method_sym])
      end

      :cold
    end

    def invalidate(klass, method_sym)
      slot_id = @slot_by_method[[klass, method_sym]]
      return 0 unless slot_id

      RedCompilerNative.invalidate(@handle, slot_id)
    end

    def slab_bytes
      RedCompilerNative.slab_bytes(@handle)
    end

    def arena_bytes
      RedCompilerNative.arena_bytes(@handle)
    end

    def compact
      slab_before = slab_bytes
      arena_before = arena_bytes
      reclaimed = RedCompilerNative.compact(@handle)
      raise "RedCompilerNative.compact failed" if reclaimed < 0

      {
        reclaimed_buckets: reclaimed,
        slab_bytes_before: slab_before,
        slab_bytes_after: slab_bytes,
        arena_bytes_before: arena_before,
        arena_bytes_after: arena_bytes
      }
    end

    private

    def allocate_slot(klass, method_sym)
      key = [klass, method_sym]
      @slot_by_method[key] ||= begin
        id = @next_slot
        @next_slot += 1
        id
      end
    end

    def method_namespace(klass, method_sym)
      RedCompiler.method_namespace(klass, method_sym)
    end

    def const_lookup_chain(klass)
      chain = [klass]
      name = klass.name
      if name && !name.empty?
        parts = name.split("::")
        while parts.length > 1
          parts.pop
          mod = begin
            Object.const_get(parts.join("::"))
          rescue NameError
            nil
          end
          chain << mod if mod.is_a?(Module) && !chain.include?(mod)
        end
      end
      chain << Object unless chain.include?(Object)
      chain
    end

    def hex_payload(str)
      RedCompiler.hex_payload(str)
    end

    def method_arity_range(unbound)
      iseq = RubyVM::InstructionSequence.of(unbound)
      return [unbound.arity, unbound.arity] unless iseq

      params = iseq.to_a[11] || {}
      lead = params.fetch(:lead_num, 0)
      opt = params[:opt]
      opt_cnt = opt.is_a?(Array) && opt.length >= 2 ? (opt.length - 1) : 0
      [lead, lead + opt_cnt]
    end

    def install_wrapper(klass, method_sym, arity_or_pair, slot_id)
      min_arity, max_arity = arity_or_pair.is_a?(Array) ? arity_or_pair : [arity_or_pair, arity_or_pair]
      return if min_arity < 0 || max_arity > 6

      vis = if klass.private_method_defined?(method_sym, false)
              :private
            elsif klass.protected_method_defined?(method_sym, false)
              :protected
            else
              :public
            end

      orig_sym = :"__red_orig_#{method_sym}_#{slot_id}"
      packed_arity = min_arity == max_arity ? min_arity : (min_arity | (max_arity << 8))

      @installing_wrapper[[klass, method_sym]] = true
      begin
        klass.alias_method(orig_sym, method_sym) unless klass.method_defined?(orig_sym, false) || klass.private_method_defined?(orig_sym, false) || klass.protected_method_defined?(orig_sym, false)
        unless RedCompilerNative.install_direct(@handle, slot_id, klass, method_sym.to_s, orig_sym.to_s, packed_arity)
          return unless min_arity == max_arity && max_arity <= 2

          orig_mid_idx = RedCompilerNative.intern_id(orig_sym.to_s)
          packed = ((@handle & 0x0FFF_FFFF) << 36) | ((slot_id & 0xFFFF_FFFF) << 4) | (min_arity & 0xF)
          case min_arity
          when 0
            klass.define_method(method_sym) do
              RedCompilerNative.invoke(packed, self, orig_mid_idx, 0x04, 0x04)
            end
          when 1
            klass.define_method(method_sym) do |a|
              RedCompilerNative.invoke(packed, self, orig_mid_idx, a, 0x04)
            end
          when 2
            klass.define_method(method_sym) do |a, b|
              RedCompilerNative.invoke(packed, self, orig_mid_idx, a, b)
            end
          end
        end
        klass.send(vis, method_sym) unless vis == :public
      ensure
        @installing_wrapper.delete([klass, method_sym])
      end
    end

    def install_method_added_hook(klass)
      return if @hooked_classes[klass]

      @hooked_classes[klass] = true
      engine = self
      klass.define_singleton_method(:method_added) do |added_sym|
        engine.send(:on_method_added, self, added_sym)
        super(added_sym)
      end
    end

    def on_method_added(klass, method_sym)
      return if @installing_wrapper[[klass, method_sym]]
      return if method_sym.to_s.start_with?("__red_orig_")

      slot_id = @slot_by_method[[klass, method_sym]]
      RedCompilerNative.bump_method_epoch
      return unless slot_id

      @class_epochs[klass] += 1
      RedCompilerNative.invalidate(@handle, slot_id)
      orig_sym = :"__red_orig_#{method_sym}_#{slot_id}"
      klass.remove_method(orig_sym) if klass.method_defined?(orig_sym, false) || klass.private_method_defined?(orig_sym, false)
    end

    def lower_unbound_method(klass, unbound)
      RedCompiler.lower_unbound_method(klass, unbound, @slot_by_method, @arity_by_method)
    end
  end

  def self.method_namespace(klass, method_sym)
    "ruby:#{RUBY_VERSION}:#{klass.name || klass.object_id}##{method_sym}"
  end

  def self.hex_payload(str)
    b = str.b
    b.empty? ? "-" : b.unpack1("H*")
  end

  def self.encode_array_elems(arr)
    return nil unless arr.is_a?(Array) && arr.length <= 32

    toks = arr.map do |el|
      if el.is_a?(Integer) && el >= -(1 << 62) && el < (1 << 62)
        "I:#{el}"
      elsif el.equal?(true)
        "B:1"
      elsif el.equal?(false)
        "B:0"
      elsif el.nil?
        "N"
      elsif el.is_a?(Symbol)
        "Y:#{hex_payload(el.name)}"
      elsif el.is_a?(String)
        tag = el.frozen? ? "S" : "M"
        "#{tag}:#{hex_payload(el)}"
      elsif el.is_a?(Float)
        "F:#{[el].pack("G").unpack1("H*")}"
      else
        return nil
      end
    end
    "DUPARRAY #{arr.length} #{toks.join(" ")}".rstrip
  end

  def self.lower_unbound_method(klass, unbound, slot_by_method = {}, arity_by_method = {})
    iseq = RubyVM::InstructionSequence.of(unbound)
    raise "no ISEQ available for #{klass}##{unbound.name}" unless iseq

    arr = iseq.to_a
    meta = arr[4]
    params = arr[11] || {}
    insns = arr[13]

    local_size = meta.fetch(:local_size)
    lead_num = params.fetch(:lead_num, 0)
    opt_labels = params[:opt]
    lines = if opt_labels.is_a?(Array) && !opt_labels.empty?
              opt_ids = opt_labels.map { |l| l.to_s.delete_prefix("label_") }
              ["HEADER #{local_size} #{lead_num} #{opt_ids.join(" ")}"]
            else
              ["HEADER #{local_size} #{lead_num}"]
            end

    extra_param_keys = params.keys - %i[lead_num opt use_block]
    unless extra_param_keys.empty?
      lines << "UNSUPPORTED_PARAMS"
      return lines.join("\n") + "\n"
    end

    if params[:use_block]
      uses_block = insns.any? do |item|
        next false unless item.is_a?(Array)

        case item[0]
        when :invokesuper, :invokeblock, :getblockparam, :getblockparamproxy, :send
          true
        when :opt_send_without_block
          mid = item[1].fetch(:mid)
          mid == :block_given? || mid == :iterator?
        else
          false
        end
      end
      if uses_block
        lines << "UNSUPPORTED_PARAMS_BLOCK"
        return lines.join("\n") + "\n"
      end
    end

    has_side_effects = !opt_labels.nil? || lead_num > 2 || insns.any? do |item|
      next false unless item.is_a?(Array)

      op = item[0]
      case op
      when :setinstancevariable, :definedivar, :opt_getconstant_path, :newarray, :newhash,
           :putstring, :putchilledstring, :duparray, :objtostring, :anytostring, :concatstrings,
           :opt_new, :opt_aref, :opt_aset, :opt_not, :opt_nil_p, :opt_empty_p,
           :opt_length, :opt_size, :opt_succ, :opt_ltlt
        true
      when :putobject
        !item[1].is_a?(Integer) && !item[1].equal?(true) && !item[1].equal?(false) && !item[1].nil?
      when :opt_send_without_block
        ci = item[1]
        flag = ci.fetch(:flag, 0)
        mid = ci.fetch(:mid)
        argc = ci.fetch(:orig_argc)
        pair = arity_by_method[[klass, mid]]
        !((flag & 0x04) != 0 && slot_by_method[[klass, mid]] && argc <= 2 && (pair.nil? || pair == [argc, argc]))
      else
        false
      end
    end

    insns.each do |item|
      case item
      when Integer
        next
      when Symbol
        s = item.to_s
        next if s.start_with?("RUBY_EVENT_")
        raise "unexpected bare symbol #{item}" unless s.start_with?("label_")

        lines << "LABEL #{s.delete_prefix("label_")}"
      when Array
        op = item[0]
        case op
        when :putself
          lines << "PUTSELF"
        when :putnil
          lines << "PUTNIL"
        when :putobject_INT2FIX_0_
          lines << "PUTFIX 0"
        when :putobject_INT2FIX_1_
          lines << "PUTFIX 1"
        when :putobject
          obj = item[1]
          if obj.is_a?(Integer) && obj >= -(1 << 62) && obj < (1 << 62)
            lines << "PUTFIX #{obj}"
          elsif obj.equal?(true)
            lines << "PUTBOOL 1"
          elsif obj.equal?(false)
            lines << "PUTBOOL 0"
          elsif obj.nil?
            lines << "PUTNIL"
          elsif obj.is_a?(Symbol)
            lines << "PUTSYM_HEX #{hex_payload(obj.name)}"
          elsif obj.is_a?(String)
            lines << "PUTSTR_FROZEN_HEX #{hex_payload(obj)}"
          elsif obj.is_a?(Float)
            lines << "PUTFLOAT_HEX #{[obj].pack("G").unpack1("H*")}"
          else
            lines << "UNSUPPORTED_PUTOBJECT"
          end
        when :duparray
          line = encode_array_elems(item[1])
          lines << (line || "UNSUPPORTED_duparray")
        when :putstring, :putchilledstring
          lines << "PUTSTR_MUT_HEX #{hex_payload(item[1])}"
        when :opt_str_freeze
          if item[1].is_a?(String)
            lines << "PUTSTR_FROZEN_HEX #{hex_payload(item[1])}"
          else
            lines << "UNSUPPORTED_opt_str_freeze"
          end
        when :opt_str_uminus
          if item[1].is_a?(String) && (item[2].fetch(:flag, 0) & 0x10) != 0
            lines << "PUTSTR_FROZEN_HEX #{hex_payload(item[1])}"
          else
            lines << "UNSUPPORTED_opt_str_uminus"
          end
        when :pop
          lines << "POP"
        when :dup
          lines << "DUP"
        when :dupn
          lines << "DUPN #{item[1]}"
        when :nop
          lines << "NOP"
        when :swap
          lines << "SWAP"
        when :topn
          lines << "TOPN #{item[1]}"
        when :setn
          lines << "SETN #{item[1]}"
        when :adjuststack
          lines << "ADJUSTSTACK #{item[1]}"
        when :getlocal_WC_0
          lines << "GETLOCAL #{item[1]}"
        when :setlocal_WC_0
          lines << "SETLOCAL #{item[1]}"
        when :getinstancevariable
          lines << "GETIVAR_HEX #{hex_payload(item[1].name)}"
        when :setinstancevariable
          lines << "SETIVAR_HEX #{hex_payload(item[1].name)}"
        when :definedivar
          pushval = item[3]
          if pushval.equal?(true) || pushval.is_a?(String)
            lines << "DEFINED_IVAR #{hex_payload(item[1].name)} #{pushval.equal?(true) ? 1 : 0}"
          else
            lines << "UNSUPPORTED_definedivar"
          end
        when :opt_getconstant_path
          path = item[1]
          if path.is_a?(Array) && !path.empty?
            is_abs = path[0] == :"" ? 1 : 0
            segs = is_abs == 1 ? path[1..] : path
            if segs.nil? || segs.empty?
              lines << "UNSUPPORTED_GETCONST"
            else
              encoded = segs.map { |seg| hex_payload(seg.name) }.join(" ")
              lines << "GETCONST #{is_abs} #{encoded}"
            end
          else
            lines << "UNSUPPORTED_GETCONST"
          end
        when :newarray
          if item[1] <= 16
            lines << "NEWARRAY #{item[1]}"
          else
            lines << "UNSUPPORTED_newarray"
          end
        when :newhash
          if item[1] <= 16 && item[1].even?
            lines << "NEWHASH #{item[1]}"
          else
            lines << "UNSUPPORTED_newhash"
          end
        when :objtostring
          lines << "OBJTOSTRING"
        when :anytostring
          lines << "ANYTOSTRING"
        when :concatstrings
          if item[1] <= 16
            lines << "CONCATSTRINGS #{item[1]}"
          else
            lines << "UNSUPPORTED_concatstrings"
          end
        when :opt_new
          lbl = item[2]
          if lbl.is_a?(Symbol) && lbl.to_s.start_with?("label_")
            lines << "JUMP #{lbl.to_s.delete_prefix("label_")}"
          else
            lines << "UNSUPPORTED_opt_new"
          end
        when :opt_plus
          lines << "OPT_PLUS"
        when :opt_minus
          lines << "OPT_MINUS"
        when :opt_mult
          lines << "OPT_MULT"
        when :opt_eq, :opt_neq, :opt_lt, :opt_le, :opt_gt, :opt_ge
          lines << CMP_OPS.fetch(op)
        when :jump
          lines << "JUMP #{item[1].to_s.delete_prefix("label_")}"
        when :branchif
          lines << "BRANCHIF #{item[1].to_s.delete_prefix("label_")}"
        when :branchunless
          lines << "BRANCHUNLESS #{item[1].to_s.delete_prefix("label_")}"
        when :branchnil
          lines << "BRANCHNIL #{item[1].to_s.delete_prefix("label_")}"
        when :opt_aref
          if (item[1].fetch(:flag, 0) & 0x10) != 0 && (item[1].fetch(:flag, 0) & ~(0x10 | 0x04 | 0x08)) == 0 && item[1].fetch(:orig_argc) == 1
            lines << "OPT_AREF"
          else
            lines << "UNSUPPORTED_SEND_FLAG_opt_aref"
          end
        when :opt_aset
          if (item[1].fetch(:flag, 0) & 0x10) != 0 && (item[1].fetch(:flag, 0) & ~(0x10 | 0x04 | 0x08)) == 0 && item[1].fetch(:orig_argc) == 2
            lines << "OPT_ASET"
          else
            lines << "UNSUPPORTED_SEND_FLAG_opt_aset"
          end
        when :opt_not
          lines << "OPT_NOT"
        when :opt_nil_p
          lines << "OPT_NIL_P"
        when :opt_empty_p
          lines << "OPT_EMPTY_P"
        when :opt_length
          lines << "OPT_LENGTH"
        when :opt_size
          lines << "OPT_SIZE"
        when :opt_succ
          lines << "OPT_SUCC"
        when :opt_ltlt
          if (item[1].fetch(:flag, 0) & 0x10) != 0 && (item[1].fetch(:flag, 0) & ~(0x10 | 0x04 | 0x08)) == 0 && item[1].fetch(:orig_argc) == 1
            lines << "OPT_LTLT"
          else
            lines << "UNSUPPORTED_SEND_FLAG_opt_ltlt"
          end
        when :opt_send_without_block
          callinfo = item[1]
          mid = callinfo.fetch(:mid)
          argc = callinfo.fetch(:orig_argc)
          flag = callinfo.fetch(:flag, 0)
          simple = (flag & 0x10) != 0 && (flag & ~(0x10 | 0x04 | 0x08)) == 0
          if !simple || argc > 16
            lines << "UNSUPPORTED_SEND_FLAG_#{mid}"
          else
            callee_slot = slot_by_method[[klass, mid]]
            pair = arity_by_method[[klass, mid]]
            if op == :opt_send_without_block && !has_side_effects && (flag & 0x04) != 0 && callee_slot && argc <= 2 && (pair.nil? || pair == [argc, argc])
              lines << "SEND_SELF_SLOT #{callee_slot} #{argc}"
            else
              is_fcall = (flag & 0x04) != 0 ? 1 : 0
              lines << "SEND_RT #{argc} #{is_fcall} #{hex_payload(mid.name)}"
            end
          end
        when :leave
          lines << "LEAVE"
        else
          lines << "UNSUPPORTED_#{op}"
        end
      end
    end

    lines.join("\n") + "\n"
  end

  class ActorSystem
    def initialize(slab_path, max_slots: 256, arena_bytes: 2 * 1024 * 1024, workers: 4, reductions: 2000)
      @handle = RedCompilerNative.actor_open(slab_path, max_slots, arena_bytes, workers, reductions)
      raise "failed to open ActorSystem at #{slab_path}" unless @handle

      @next_slot = 1
      @slot_by_method = {}
    end

    def close
      return unless @handle

      RedCompilerNative.actor_close(@handle)
      @handle = nil
    end

    def compile(klass, method_sym, quality: :sealed)
      slot_id = allocate_slot(klass, method_sym)
      unbound = klass.instance_method(method_sym)
      raise ArgumentError, "actor behavior must have arity 2 (state, msg)" unless unbound.arity == 2

      yarv_text = RedCompiler.lower_unbound_method(klass, unbound)
      ns = RedCompiler.method_namespace(klass, method_sym)
      if RedCompilerNative.actor_matches_key(@handle, slot_id, ns, yarv_text, 1)
        return :warm
      end

      q_code = QUALITY_CODES.fetch(quality)
      outcome = RedCompilerNative.actor_paint_yarv(@handle, slot_id, ns, yarv_text, 1, q_code)
      raise "failed to compile pure actor behavior #{klass}##{method_sym} (outcome=#{outcome})" unless outcome > 0

      :compiled
    end

    def spawn(klass, method_sym, init_state = 0)
      slot_id = @slot_by_method.fetch([klass, method_sym]) { raise "uncompiled actor behavior #{klass}##{method_sym}" }
      RedCompilerNative.actor_spawn(@handle, slot_id, init_state)
    end

    def spawn_supervised(klass, method_sym, init_state = 0, max_restarts: 3)
      slot_id = @slot_by_method.fetch([klass, method_sym]) { raise "uncompiled actor behavior #{klass}##{method_sym}" }
      RedCompilerNative.actor_spawn_supervised(@handle, slot_id, init_state, max_restarts)
    end

    def send(pid, msg, from: 0)
      RedCompilerNative.actor_send(@handle, from, pid, msg)
    end

    def state(pid)
      RedCompilerNative.actor_state(@handle, pid)
    end

    def wait_idle(timeout_ms: 5000)
      RedCompilerNative.actor_wait_idle(@handle, timeout_ms)
    end

    def metrics
      arr = RedCompilerNative.actor_metrics(@handle)
      return nil unless arr

      {
        spawned: arr[0],
        messages_sent: arr[1],
        messages_processed: arr[2],
        preemptions: arr[3],
        crashes: arr[4],
        supervisor_restarts: arr[5]
      }
    end

    private

    def allocate_slot(klass, method_sym)
      @slot_by_method[[klass, method_sym]] ||= begin
        id = @next_slot
        @next_slot += 1
        id
      end
    end
  end
end
