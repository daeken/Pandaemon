-- Shipped pre-content schema (versions 0 and 1); kept independently of the implementation.
CREATE TABLE IF NOT EXISTS cards (
    id INTEGER PRIMARY KEY,
    parent_id INTEGER REFERENCES cards(id),
    title TEXT NOT NULL,
    column_name TEXT NOT NULL,
    pause TEXT NOT NULL,
    revision INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS card_history (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    revision INTEGER NOT NULL,
    snapshot TEXT NOT NULL,
    actor TEXT NOT NULL,
    reason TEXT,
    origin TEXT,
    PRIMARY KEY(card_id,revision)
);
CREATE TABLE IF NOT EXISTS dependency_history (
    card_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    target_id INTEGER NOT NULL,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    PRIMARY KEY(card_id,revision,target_id,kind,name),
    FOREIGN KEY(card_id,revision) REFERENCES card_history(card_id,revision)
);
CREATE TABLE IF NOT EXISTS dependencies (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    target_id INTEGER NOT NULL REFERENCES cards(id),
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    UNIQUE(card_id,target_id,kind,name)
);
CREATE TABLE IF NOT EXISTS claims (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    generation INTEGER NOT NULL,
    worker TEXT NOT NULL,
    card_revision INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    heartbeat_at INTEGER NOT NULL,
    progress_at INTEGER NOT NULL,
    ended INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(card_id,generation)
);
CREATE TABLE IF NOT EXISTS products (
    id INTEGER PRIMARY KEY,
    card_id INTEGER NOT NULL REFERENCES cards(id),
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    revision INTEGER NOT NULL,
    kind TEXT NOT NULL,
    creator TEXT NOT NULL,
    payload TEXT NOT NULL,
    criteria TEXT NOT NULL,
    UNIQUE(card_id,name,revision),
    UNIQUE(card_id,generation,name),
    FOREIGN KEY(card_id,generation) REFERENCES claims(card_id,generation)
);
CREATE TABLE IF NOT EXISTS claim_inputs (
    card_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products(id),
    product_revision INTEGER NOT NULL,
    PRIMARY KEY(card_id,generation,product_id,product_revision),
    FOREIGN KEY(card_id,generation) REFERENCES claims(card_id,generation)
);
CREATE TABLE IF NOT EXISTS product_inputs (
    product_id INTEGER NOT NULL REFERENCES products(id),
    input_id INTEGER NOT NULL REFERENCES products(id),
    input_revision INTEGER NOT NULL,
    PRIMARY KEY(product_id,input_id,input_revision)
);
CREATE TABLE IF NOT EXISTS outputs (
    card_id INTEGER NOT NULL REFERENCES cards(id),
    name TEXT NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products(id),
    PRIMARY KEY(card_id,name)
);
CREATE TABLE IF NOT EXISTS output_history (
    card_id INTEGER NOT NULL,
    generation INTEGER NOT NULL,
    name TEXT NOT NULL,
    product_id INTEGER NOT NULL REFERENCES products(id),
    PRIMARY KEY(card_id,generation,name),
    FOREIGN KEY(card_id,generation) REFERENCES claims(card_id,generation)
);
