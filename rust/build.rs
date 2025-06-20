use std::process::Command;

use vergen::EmitBuilder;
fn main() {
    println!("cargo:rerun-if-changed=./src/src_webpack");
    Command::new("rm")
        .arg("./src/webserver/bundle.js")
        .output()
        .unwrap();

    match Command::new("cmd").spawn() {
        Ok(_) => {
            println!("Assuming build on windows");
            let output = Command::new("cmd")
                .arg("/K")
                .arg("npx")
                .arg("webpack")
                .current_dir("./src_webpack")
                .output()
                .unwrap();
            println!("status: {}", output.status);
            println!("stdout: {}", String::from_utf8_lossy(&output.stdout));
            println!("stderr: {}", String::from_utf8_lossy(&output.stderr));
            assert!(output.status.success());

            // move webpack results to rust webserver src
            let _ = Command::new("cmd")
                .arg("/K")
                .arg("move")
                .arg("./src_webpack/bundle.js")
                .arg("./src/webserver")
                .output()
                .unwrap();
            let _ = Command::new("cmd")
                .arg("/K")
                .arg("move")
                .arg("./src_webpack/index.html")
                .arg("./src/webserver")
                .output()
                .unwrap();
        }
        Err(_) => {
            println!("Assuming build on linux");
            let output = Command::new("npx")
                .arg("webpack")
                .current_dir("./src_webpack")
                .output()
                .unwrap();
            println!("status: {}", output.status);
            println!("stdout: {}", String::from_utf8_lossy(&output.stdout));
            println!("stderr: {}", String::from_utf8_lossy(&output.stderr));
            assert!(output.status.success());

            // move webpack results to rust webserver src
            let _ = Command::new("mv")
                .arg("./src_webpack/bundle.js")
                .arg("./src/webserver")
                .output()
                .unwrap();
            let _ = Command::new("mv")
                .arg("./src_webpack/index.html")
                .arg("./src/webserver")
                .output()
                .unwrap();
        }
    }

    embuild::espidf::sysenv::output();
    let _ = EmitBuilder::builder().all_git().all_build().emit();
}
