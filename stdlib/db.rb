# Red Standard Library — SQLite & Database helpers over Dirty-I/O NIF lanes
# Pure Ruby compiled to portable `stdlib.red.pkg` (ADR-020 / ADR-022).

def red_db_version
  nif_call("sqlite_version")
end

def red_db_open(path)
  nif_call("sqlite_open", [path])
end

def red_db_close(db)
  nif_call("sqlite_close", [db])
end

def red_db_exec(db, sql)
  nif_call("sqlite_exec", [db, sql])
end

def red_db_query(db, sql)
  nif_call("sqlite_query", [db, sql])
end

def red_db_query_one(db, sql)
  rows = red_db_query(db, sql)
  if rows.nil? || rows.length == 0
    return nil
  end
  rows[0]
end

def red_db_exec_async(db, sql, tag)
  nif_call_async("sqlite_exec", [db, sql], tag)
end

def red_db_query_async(db, sql, tag)
  nif_call_async("sqlite_query", [db, sql], tag)
end

module Red
  module DB
    class Sqlite
      attr_reader :handle

      def initialize(path)
        @handle = nif_call("sqlite_open", [path])
      end

      def exec(sql)
        nif_call("sqlite_exec", [@handle, sql])
      end

      def query(sql)
        nif_call("sqlite_query", [@handle, sql])
      end

      def query_one(sql)
        red_db_query_one(@handle, sql)
      end

      def close
        nif_call("sqlite_close", [@handle])
      end
    end
  end
end
