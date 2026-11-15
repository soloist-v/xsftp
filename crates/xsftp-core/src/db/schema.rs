diesel::table! {
    sessions (id) {
        id -> Text,
        name -> Text,
        protocol -> Text,
        host -> Nullable<Text>,
        port -> Nullable<Integer>,
        username -> Nullable<Text>,
        auth_kind -> Text,
        key_path -> Nullable<Text>,
        keyring_id -> Nullable<Text>,
        secret_blob -> Nullable<Text>,
        ftp_passive -> Integer,
        ftp_explicit_tls -> Integer,
        home_dir -> Text,
        created_at -> Text,
        updated_at -> Text,
        sort_order -> Integer,
    }
}

diesel::table! {
    known_hosts (host, port, key_type) {
        host -> Text,
        port -> Integer,
        key_type -> Text,
        fingerprint -> Text,
        public_key -> Text,
    }
}

diesel::table! {
    themes (id) {
        id -> Text,
        name -> Text,
        builtin -> Integer,
        tokens -> Text,
    }
}

diesel::table! {
    settings (key) {
        key -> Text,
        value -> Text,
    }
}

diesel::table! {
    windows (id) {
        id -> Text,
        pos_x -> Nullable<Integer>,
        pos_y -> Nullable<Integer>,
        width -> Nullable<Integer>,
        height -> Nullable<Integer>,
        sort_index -> Integer,
    }
}

diesel::table! {
    tabs (id) {
        id -> Text,
        window_id -> Text,
        kind -> Text,
        session_id -> Nullable<Text>,
        path -> Nullable<Text>,
        sort_index -> Integer,
        active -> Integer,
        pane -> Text,
    }
}

diesel::table! {
    transfer_tasks (id) {
        id -> Text,
        parent_id -> Nullable<Text>,
        op -> Text,
        source_session_id -> Text,
        source_name -> Text,
        source_path -> Text,
        dest_session_id -> Text,
        dest_name -> Text,
        dest_path -> Text,
        is_dir -> Integer,
        total_bytes -> Nullable<BigInt>,
        cached_bytes -> BigInt,
        written_bytes -> BigInt,
        cache_path -> Nullable<Text>,
        status -> Text,
        error -> Nullable<Text>,
        created_at -> Text,
        updated_at -> Text,
        payload -> Nullable<Text>,
    }
}
