use leptos::{ev, html::Input, prelude::*};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use web_sys::KeyboardEvent;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoData {
    pub id: Uuid,
    pub title: String,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Todos(pub Vec<TodoData>);

const STORAGE_KEY: &str = "todos-leptos";

impl Default for Todos {
    fn default() -> Self {
        let starting_todos = window()
            .local_storage()
            .ok()
            .flatten()
            .and_then(|storage| {
                storage
                    .get_item(STORAGE_KEY)
                    .ok()
                    .flatten()
                    .and_then(|value| serde_json::from_str::<Vec<TodoData>>(&value).ok())
            })
            .unwrap_or_default();
        Self(starting_todos)
    }
}

impl Todos {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn add(&mut self, todo: TodoData) {
        self.0.push(todo);
    }

    pub fn remove(&mut self, id: Uuid) {
        self.0.retain(|todo| todo.id != id);
    }

    pub fn remaining(&self) -> usize {
        self.0.iter().filter(|todo| !todo.completed).count()
    }

    pub fn completed(&self) -> usize {
        self.0.iter().filter(|todo| todo.completed).count()
    }

    pub fn toggle_all(&mut self) {
        let all_complete = self.remaining() == 0;
        for todo in &mut self.0 {
            todo.completed = !all_complete;
        }
    }

    fn clear_completed(&mut self) {
        self.0.retain(|todo| !todo.completed);
    }
}

#[derive(Clone)]
pub struct Todo {
    pub id: Uuid,
    pub title: RwSignal<String>,
    pub completed: RwSignal<bool>,
}

impl Todo {
    pub fn from_data(data: TodoData) -> Self {
        Self {
            id: data.id,
            title: RwSignal::new(data.title),
            completed: RwSignal::new(data.completed),
        }
    }

    pub fn to_data(&self) -> TodoData {
        TodoData {
            id: self.id,
            title: self.title.get(),
            completed: self.completed.get(),
        }
    }

    pub fn toggle(&self) {
        self.completed.update(|c| *c = !*c);
    }
}

const ESCAPE_KEY: u32 = 27;
const ENTER_KEY: u32 = 13;

#[component]
pub fn TodoMVC() -> impl IntoView {
    let (todos, set_todos) = signal(Todos::default());
    provide_context(set_todos);

    let (mode, set_mode) = signal(Mode::Active);

    window_event_listener(ev::hashchange, move |_| {
        let new_mode = location_hash().map(|hash| route(&hash)).unwrap_or_default();
        set_mode.set(new_mode);
    });

    let input_ref = NodeRef::<Input>::new();
    let add_todo = move |ev: KeyboardEvent| {
        let input = input_ref.get().unwrap();
        ev.stop_propagation();
        if ev.key_code() == ENTER_KEY {
            let title = input.value().trim().to_string();
            if !title.is_empty() {
                set_todos.update(|t| {
                    t.add(TodoData {
                        id: Uuid::new_v4(),
                        title: title.clone(),
                        completed: false,
                    })
                });
                input.set_value("");
            }
        }
    };

    let filtered_todos = move || {
        let all_todos = todos.get();
        all_todos
            .0
            .iter()
            .filter(|td| match mode.get() {
                Mode::All => true,
                Mode::Active => !td.completed,
                Mode::Completed => td.completed,
            })
            .cloned()
            .collect::<Vec<_>>()
    };

    // Save to localStorage
    Effect::new(move |_| {
        if let Ok(Some(storage)) = window().local_storage() {
            let json = serde_json::to_string(&todos.get()).expect("couldn't serialize Todos");
            if storage.set_item(STORAGE_KEY, &json).is_err() {
                leptos::logging::error!("error while trying to set item in localStorage");
            }
        }
    });

    Effect::new(move |_| {
        if let Some(input) = input_ref.get() {
            let _ = input.focus();
        }
    });

    view! {
        <main>
            <section class="todoapp">
                <header class="header">
                    <h1>"todos"</h1>
                    <input
                        class="new-todo"
                        placeholder="What needs to be done?"
                        autofocus
                        on:keydown=add_todo
                        node_ref=input_ref
                    />
                </header>
                <section class="main" class:hidden=move || todos.get().is_empty()>
                    <input
                        id="toggle-all"
                        class="toggle-all"
                        type="checkbox"
                        prop:checked=move || { todos.get().remaining() > 0 }
                        on:input=move |_| set_todos.update(|t| t.toggle_all())
                    />
                    <label for="toggle-all">"Mark all as complete"</label>
                    <ul class="todo-list">
                        <For each=filtered_todos key=|todo| todo.id let:todo>
                            <TodoView todo=todo set_todos=set_todos.clone()/>
                        </For>
                    </ul>
                </section>
                <footer class="footer" class:hidden=move || todos.get().is_empty()>
                    <span class="todo-count">
                        <strong>{move || todos.get().remaining().to_string()}</strong>
                        {move || if todos.get().remaining() == 1 { " item" } else { " items" }}
                        " left"
                    </span>
                    <ul class="filters">
                        <li>
                            <a href="#/" class:selected=move || mode.get() == Mode::All>"All"</a>
                        </li>
                        <li>
                            <a href="#/active" class:selected=move || mode.get() == Mode::Active>"Active"</a>
                        </li>
                        <li>
                            <a href="#/completed" class:selected=move || mode.get() == Mode::Completed>"Completed"</a>
                        </li>
                    </ul>
                    <button
                        class="clear-completed hidden"
                        class:hidden=move || todos.get().completed() == 0
                        on:click=move |_| set_todos.update(|t| t.clear_completed())
                    >
                        "Clear completed"
                    </button>
                </footer>
            </section>
            <footer class="info">
                <p>"Double-click to edit a todo"</p>
            </footer>
        </main>
    }
}

#[component]
pub fn TodoView(todo: TodoData, set_todos: WriteSignal<Todos>) -> impl IntoView {
    let (editing, set_editing) = signal(false);
    let todo_signal = Todo::from_data(todo.clone());

    // Sync changes back to Todos
    Effect::new(move |_| {
        let id = todo_signal.id;
        let title_signal = todo_signal.title.clone();
        let completed_signal = todo_signal.completed.clone();
        set_todos.update(|todos| {
            if let Some(td) = todos.0.iter_mut().find(|td| td.id == id) {
                td.title = title_signal.get();
                td.completed = completed_signal.get();
            }
        });
    });

    let todo_input = NodeRef::<Input>::new();

    let save = move |value: &str| {
        let value = value.trim();
        if value.is_empty() {
            set_todos.update(|t| t.remove(todo_signal.id));
        } else {
            todo_signal.title.set(value.to_string());
        }
        set_editing.set(false);
    };

    view! {
        <li class="todo" class:editing=editing class:completed=move || todo_signal.completed.get()>
            <div class="view">
                <input
                    node_ref=todo_input
                    class="toggle"
                    type="checkbox"
                    bind:checked=todo_signal.completed
                />
                <label on:dblclick=move |_| {
                    set_editing.set(true);
                    if let Some(input) = todo_input.get() {
                        _ = input.focus();
                    }
                }>
                    {move || todo_signal.title.get()}
                </label>
                <button
                    class="destroy"
                    on:click=move |_| set_todos.update(|t| t.remove(todo_signal.id))
                ></button>
            </div>

            {move || {
                if editing.get() {
                    Some(view! {
                        <input
                            class="edit"
                            class:hidden=move || !editing.get()
                            prop:value=move || todo_signal.title.get()
                            on:focusout:target=move |ev| save(&ev.target().value())
                            on:keyup:target=move |ev| {
                                let key_code = ev.key_code();
                                if key_code == ENTER_KEY {
                                    save(&ev.target().value());
                                } else if key_code == ESCAPE_KEY {
                                    set_editing.set(false);
                                }
                            }
                        />
                    })
                } else {
                    None
                }
            }}
        </li>
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Active,
    Completed,
    #[default]
    All,
}

pub fn route(hash: &str) -> Mode {
    match hash {
        "/active" => Mode::Active,
        "/completed" => Mode::Completed,
        _ => Mode::All,
    }
}
