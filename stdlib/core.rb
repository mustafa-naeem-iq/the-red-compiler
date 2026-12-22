# Red Standard Library — Core utilities, Result helpers, and Universal FFI wrappers
# Pure Ruby compiled to portable `stdlib.red.pkg` (ADR-020 / ADR-022).

def red_ok(value)
  [:ok, value]
end

def red_err(reason)
  [:err, reason]
end

def red_is_ok(res)
  return false if res.nil?
  res[0] == :ok
end

def red_is_err(res)
  return true if res.nil?
  res[0] == :err
end

def red_unwrap_or(res, fallback)
  if red_is_ok(res)
    res[1]
  else
    fallback
  end
end

def red_default(val, fallback)
  if val.nil?
    fallback
  else
    val
  end
end

def red_abs(n)
  if n < 0
    -n
  else
    n
  end
end

def red_min(a, b)
  if a < b
    a
  else
    b
  end
end

def red_max(a, b)
  if a > b
    a
  else
    b
  end
end

def red_clamp(val, lo, hi)
  if val < lo
    lo
  elsif val > hi
    hi
  else
    val
  end
end

def red_sum(items)
  total = 0
  items.each do |x|
    total = total + x
  end
  total
end

def red_str_blank?(s)
  return true if s.nil?
  s.strip.length == 0
end

# --- Universal FFI (Tier 2 C-ABI plug over Dirty-I/O lanes, zero ruby.h) ---

def red_ffi_open(path)
  nif_call("ffi_open", [path])
end

def red_ffi_sym(lib_handle, sym_name)
  nif_call("ffi_sym", [lib_handle, sym_name])
end

def red_ffi_close(lib_handle)
  nif_call("ffi_close", [lib_handle])
end

def red_ffi_call(sym_handle, ret_type, arg_types, args)
  nif_call("ffi_call", [sym_handle, ret_type, arg_types, args])
end

def red_ffi_call_async(sym_handle, ret_type, arg_types, args, tag)
  nif_call_async("ffi_call", [sym_handle, ret_type, arg_types, args], tag)
end
