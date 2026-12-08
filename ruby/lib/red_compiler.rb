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
      yarv_text = lower_unbound_method(klass, unbound)
      ns = method_namespace(klass, method_sym)
      epoch = @class_epochs[klass]
      q_code = QUALITY_CODES.fetch(quality)

      outcome = RedCompilerNative.paint_yarv(@handle, slot_id, ns, yarv_text, epoch, q_code)
      return false unless outcome > 0

      install_wrapper(klass, method_sym, unbound.arity, slot_id)
      true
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

      if RedCompilerNative.matches_active_key(@handle, slot_id, ns, yarv_text, epoch)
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
            RedCompilerNative.paint_yarv(handle, slot_id, ns, yarv_text, epoch_map[klass], 1)
          elsif calls == polished_at
            RedCompilerNative.paint_yarv(handle, slot_id, ns, yarv_text, epoch_map[klass], 2)
          elsif calls >= sealed_at
            RedCompilerNative.paint_yarv(handle, slot_id, ns, yarv_text, epoch_map[klass], 3)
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
      "ruby:#{RUBY_VERSION}:#{klass.name || klass.object_id}##{method_sym}"
    end

    def install_wrapper(klass, method_sym, arity, slot_id)
      return if arity < 0 || arity > 2

      orig_sym = :"__red_orig_#{method_sym}_#{slot_id}"
      orig_mid_idx = RedCompilerNative.intern_id(orig_sym.to_s)
      packed = ((@handle & 0x0FFF_FFFF) << 36) | ((slot_id & 0xFFFF_FFFF) << 4) | (arity & 0xF)

      @installing_wrapper[[klass, method_sym]] = true
      begin
        klass.alias_method(orig_sym, method_sym) unless klass.method_defined?(orig_sym, false) || klass.private_method_defined?(orig_sym, false)
        case arity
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
      return unless slot_id

      @class_epochs[klass] += 1
      RedCompilerNative.invalidate(@handle, slot_id)
      orig_sym = :"__red_orig_#{method_sym}_#{slot_id}"
      klass.remove_method(orig_sym) if klass.method_defined?(orig_sym, false) || klass.private_method_defined?(orig_sym, false)
    end

    def lower_unbound_method(klass, unbound)
      iseq = RubyVM::InstructionSequence.of(unbound)
      raise "no ISEQ available for #{klass}##{unbound.name}" unless iseq

      arr = iseq.to_a
      meta = arr[4]
      params = arr[11]
      insns = arr[13]

      local_size = meta.fetch(:local_size)
      lead_num = params.fetch(:lead_num, 0)
      lines = ["HEADER #{local_size} #{lead_num}"]

      insns.each do |item|
        case item
        when Integer, :RUBY_EVENT_LINE, :RUBY_EVENT_CALL, :RUBY_EVENT_RETURN
          next
        when Symbol
          s = item.to_s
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
            else
              lines << "UNSUPPORTED_PUTOBJECT"
            end
          when :pop
            lines << "POP"
          when :dup
            lines << "DUP"
          when :getlocal_WC_0
            lines << "GETLOCAL #{item[1]}"
          when :setlocal_WC_0
            lines << "SETLOCAL #{item[1]}"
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
          when :opt_send_without_block
            callinfo = item[1]
            mid = callinfo.fetch(:mid)
            argc = callinfo.fetch(:orig_argc)
            callee_slot = @slot_by_method[[klass, mid]]
            if callee_slot && argc <= 2
              lines << "SEND_SELF_SLOT #{callee_slot} #{argc}"
            else
              lines << "UNSUPPORTED_SEND_#{mid}"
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
  end
end
