fn main() {
    lbf_build::Resources { product: "LBF Rec", description: "LBF Rec — microphone and system-audio recorder", icon: Some("res/app.ico"), manifest: true }
        .compile();
}
