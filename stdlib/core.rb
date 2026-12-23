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

def red_str_repeat(s, n)
  return "" if s.nil? || n <= 0
  out = ""
  i = 0
  while i < n
    out = out + s
    i = i + 1
  end
  out
end

def red_str_rjust(s, width, pad = " ")
  str = s.nil? ? "" : s.to_s
  return str if str.length >= width
  return str if pad.nil? || pad.length == 0
  needed = width - str.length
  prefix = ""
  while prefix.length < needed
    prefix = prefix + pad
  end
  if prefix.length > needed
    prefix = prefix[0...needed]
  end
  prefix + str
end

def red_arr_uniq(arr)
  return [] if arr.nil?
  out = []
  seen = {}
  arr.each do |x|
    if !seen.has_key?(x)
      seen[x] = true
      out.push(x)
    end
  end
  out
end

def red_arr_chunk(arr, size)
  return [] if arr.nil? || size <= 0
  out = []
  cur = []
  arr.each do |x|
    cur.push(x)
    if cur.length == size
      out.push(cur)
      cur = []
    end
  end
  if cur.length > 0
    out.push(cur)
  end
  out
end

def red_arr_flatten_one(arr)
  return [] if arr.nil?
  out = []
  arr.each do |x|
    if x.is_a?(Array)
      x.each do |y|
        out.push(y)
      end
    else
      out.push(x)
    end
  end
  out
end

def red_map_pick(map, keys)
  return {} if map.nil? || keys.nil?
  out = {}
  keys.each do |k|
    if map.has_key?(k)
      out[k] = map[k]
    end
  end
  out
end

def red_map_omit(map, keys)
  return {} if map.nil?
  skip = {}
  if !keys.nil?
    keys.each do |k|
      skip[k] = true
    end
  end
  out = {}
  map.each do |k, v|
    if !skip.has_key?(k)
      out[k] = v
    end
  end
  out
end

module Red
  module Core
    def self.str_repeat(s, n)
      red_str_repeat(s, n)
    end

    def self.str_rjust(s, width, pad = " ")
      red_str_rjust(s, width, pad)
    end

    def self.arr_uniq(arr)
      red_arr_uniq(arr)
    end

    def self.arr_chunk(arr, size)
      red_arr_chunk(arr, size)
    end

    def self.arr_flatten_one(arr)
      red_arr_flatten_one(arr)
    end

    def self.map_pick(map, keys)
      red_map_pick(map, keys)
    end

    def self.map_omit(map, keys)
      red_map_omit(map, keys)
    end
  end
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
