def cfg_env(key, fallback)
  val = env_get(key)
  if val.nil? || val == ""
    return fallback
  end
  val
end

def verify_hmac(secret, method, path, body, sig_hex)
  if sig_hex.nil?
    return false
  end
  payload = method + "\n" + path + "\n" + body
  expected = nif_call("crypto_hmac_sha256", [secret, payload])
  expected == sig_hex
end
